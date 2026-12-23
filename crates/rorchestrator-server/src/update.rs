//! Updates of the program itself: `src/lib/appUpdater.js` and `src/lib/updater/updater.js`,
//! with the releases of this fork in place of the npm package. The file is only replaced when
//! its hash is the one that GitHub states for it and it starts.

use jsval::{Js, Value, env::now_ms, json};
use rorchestrator_exec::http::{Request, fetch};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const RELEASES: &str = "https://github.com/RidTheWann/ROrchestrator/releases";
const LATEST: &str = "https://api.github.com/repos/RidTheWann/ROrchestrator/releases/latest";
const MAX_BYTES: u64 = 300 << 20;
/// Where the updater tells how far it is while the server is down.
const STATUS_PORT: u16 = 20129;
const RETRIES: u32 = 3;

type Result<T> = std::result::Result<T, String>;

pub struct Release {
    pub version: String,
    assets: Value,
}

/// Tests point a debug build at a server of their own.
fn test_url() -> Option<String> {
    std::env::var("RORCHESTRATOR_UPDATE_URL").ok().filter(|_| cfg!(debug_assertions))
}

pub async fn latest() -> Result<Release> {
    let url = test_url().unwrap_or_else(|| LATEST.into());
    let answer = fetch(Request::get(url, json!({"User-Agent": "ROrchestrator"})), &Value::Null).await;
    let info = answer.map_err(|e| e.to_string())?.json().await.ok_or("The release list is not readable")?;
    let tag = info.at("tag_name").non_empty().ok_or("There is no release yet")?;
    let version = tag.strip_prefix("desktop-v").or_else(|| tag.strip_prefix('v')).unwrap_or(tag);
    if version.split('.').count() != 3 || version.split('.').any(|n| n.parse::<u32>().is_err()) {
        return Err(format!("{tag} is not a version"));
    }
    Ok(Release { version: version.into(), assets: info.at("assets").clone() })
}

/// The name of the program for this computer in a release.
pub fn asset_name() -> String {
    format!("rorchestrator-{}-{}{}", std::env::consts::OS, std::env::consts::ARCH, std::env::consts::EXE_SUFFIX)
}

fn sibling(target: &Path, ending: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_owned();
    name.push(ending);
    target.with_file_name(name)
}

/// Replaces `target` with the program of the release.
pub async fn install(release: &Release, target: &Path) -> Result<()> {
    let name = asset_name();
    let asset = release.assets.items().iter().find(|a| a.at("name").eq_str(&name));
    let asset = asset.ok_or_else(|| format!("Release {} has no {name}. See {RELEASES}", release.version))?;
    let digest = asset.at("digest").text().strip_prefix("sha256:").filter(|d| d.len() == 64);
    let digest = digest.ok_or("GitHub states no hash for the file")?.to_lowercase();
    let new = sibling(target, ".new");
    let done = async {
        download(asset.at("browser_download_url").text(), &new, &digest).await?;
        let check = tokio::process::Command::new(&new).arg("--version").kill_on_drop(true).output();
        let check = tokio::time::timeout(Duration::from_secs(20), check).await;
        let answer = check.map_err(|_| "The new program does not answer")?.map_err(|e| format!("The new program does not start: {e}"))?;
        if String::from_utf8_lossy(&answer.stdout).trim() != release.version {
            return Err("The new program is not the announced version".into());
        }
        swap(target, &new)
    };
    let done = done.await;
    let _ = std::fs::remove_file(&new);
    done
}

/// A running program can be renamed, but not overwritten on Windows.
fn swap(target: &Path, new: &Path) -> Result<()> {
    let old = sibling(target, ".old");
    let _ = std::fs::remove_file(&old);
    let refused = |e: std::io::Error| format!("Cannot replace {}: {e}", target.display());
    std::fs::rename(target, &old).map_err(refused)?;
    if let Err(e) = std::fs::rename(new, target) {
        let _ = std::fs::rename(&old, target);
        return Err(refused(e));
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

async fn download(url: &str, dest: &Path, digest: &str) -> Result<()> {
    let client = reqwest::Client::builder().https_only(test_url().is_none()).read_timeout(Duration::from_secs(60)).user_agent("ROrchestrator");
    let client = client.build().map_err(|e| e.to_string())?;
    let mut res = client.get(url).send().await.map_err(|e| e.to_string())?;
    if res.status() != 200 {
        return Err(format!("Download failed with status {}", res.status().as_u16()));
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o755);
    let mut file = options.open(dest).await.map_err(|e| format!("Cannot write to {}: {e}", dest.display()))?;
    let (mut hash, mut size) = (Sha256::new(), 0);
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        size += chunk.len() as u64;
        if size > MAX_BYTES {
            return Err("The file is too large".into());
        }
        hash.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    file.sync_all().await.map_err(|e| e.to_string())?;
    if format!("{:x}", hash.finalize()) != digest {
        return Err("The downloaded file has another hash than the release. Nothing was changed.".into());
    }
    Ok(())
}

fn allowed() -> Result<()> {
    if cfg!(debug_assertions) && test_url().is_none() {
        return Err("Update is only available in release builds".into());
    }
    Ok(())
}

/// `rorchestrator update`
pub async fn run() -> Result<()> {
    allowed()?;
    let current = env!("CARGO_PKG_VERSION");
    let release = latest().await?;
    if !crate::api::manage::is_newer(&release.version, current) {
        println!("ROrchestrator {current} is the latest version");
        return Ok(());
    }
    println!("Installing ROrchestrator {}…", release.version);
    let target = std::env::current_exe().map_err(|e| e.to_string())?;
    install(&release, &target).await?;
    println!("Updated {current} → {}. Start rorchestrator again.", release.version);
    Ok(())
}

/// Starts a copy of this program that installs the update once the server has ended.
pub fn spawn_updater(port: u16) -> Result<()> {
    allowed()?;
    if crate::ON_CALLBACK.get().is_some() {
        return Err(format!("Install the desktop program from {RELEASES}"));
    }
    let target = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = rorchestrator_db::data_dir::data_dir().join("runtime").join("updater");
    let copy = dir.join(target.file_name().unwrap_or_default());
    std::fs::create_dir_all(&dir).and_then(|()| std::fs::copy(&target, &copy)).map_err(|e| e.to_string())?;
    let arguments: Value = std::env::args().skip(1).collect();
    let mut command = std::process::Command::new(copy);
    command
        .args(["update", "--detached"])
        .env("UPDATER_TARGET", target)
        .env("UPDATER_APP_PORT", port.to_string())
        .env("UPDATER_RELAUNCH_ARGS", jsval::stringify(&arguments));
    detach(&mut command);
    command.spawn().map(drop).map_err(|e| e.to_string())
}

fn detach(command: &mut std::process::Command) {
    use std::process::Stdio;
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000 | 0x0000_0200);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
}

type Status = Arc<Mutex<Value>>;

fn note(status: &Status, phase: &str, line: &str) {
    let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
    status["phase"] = phase.into();
    if let Some(tail) = status["logTail"].as_array_mut() {
        tail.push(format!("[updater] {line}").into());
        let extra = tail.len().saturating_sub(8);
        tail.drain(..extra);
    }
    let file = rorchestrator_db::data_dir::data_dir().join("update").join("status.json");
    let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).and_then(|()| std::fs::write(&file, jsval::stringify_pretty(&status, 2)));
}

/// The copy started by [`spawn_updater`].
pub async fn run_detached() -> Result<()> {
    allowed()?;
    let var = |name: &str| std::env::var(name).map_err(|_| format!("{name} is missing"));
    let target = PathBuf::from(var("UPDATER_TARGET")?);
    let port: u16 = var("UPDATER_APP_PORT")?.parse().map_err(|_| "UPDATER_APP_PORT is not a port")?;
    let dir = rorchestrator_db::data_dir::from_env().and_then(std::path::absolute).map_err(|e| e.to_string())?;
    rorchestrator_db::init(&dir).map_err(|e| e.to_string())?;
    let status: Status = Arc::new(Mutex::new(json!({
        "phase": "starting", "packageName": "rorchestrator", "startedAt": now_ms(), "finishedAt": null, "attempt": 0,
        "maxRetries": RETRIES, "done": false, "success": false, "exitCode": null, "error": null, "logTail": [],
    })));
    if let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", STATUS_PORT)).await {
        tokio::spawn(report(listener, status.clone()));
    }
    note(&status, "waitingForExit", "waiting for the server to end");
    for _ in 0..40 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let mut result = Err(String::new());
    for attempt in 1..=RETRIES {
        status.lock().unwrap_or_else(|e| e.into_inner())["attempt"] = attempt.into();
        note(&status, "installing", &format!("attempt {attempt}/{RETRIES}"));
        result = match latest().await {
            Ok(release) => install(&release, &target).await,
            Err(e) => Err(e),
        };
        match &result {
            Ok(()) => break,
            Err(e) => note(&status, "installing", e),
        }
        if attempt < RETRIES {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
    {
        let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
        status["done"] = true.into();
        status["success"] = result.is_ok().into();
        status["error"] = result.as_ref().err().map_or(Value::Null, |e| e.as_str().into());
        status["finishedAt"] = now_ms().into();
    }
    // The old program is still there after an error, so the server comes back either way.
    let arguments = jsval::parse(&std::env::var("UPDATER_RELAUNCH_ARGS").unwrap_or_default()).unwrap_or_default();
    let mut command = std::process::Command::new(&target);
    command.args(arguments.items().iter().map(Value::text)).env_remove("UPDATER_TARGET");
    detach(&mut command);
    let started = command.spawn();
    note(&status, if result.is_ok() { "done" } else { "error" }, if started.is_ok() { "started again" } else { "cannot start again" });
    rorchestrator_db::close();
    tokio::time::sleep(Duration::from_secs(30)).await;
    result
}

/// Answers `GET /update/status` for the page that is still open.
async fn report(listener: tokio::net::TcpListener, status: Status) {
    while let Ok((mut tcp, _)) = listener.accept().await {
        let body = jsval::stringify(&status.lock().unwrap_or_else(|e| e.into_inner()));
        tokio::spawn(async move {
            let mut head = [0; 2048];
            let read = tokio::time::timeout(Duration::from_secs(5), tcp.read(&mut head)).await;
            let n = read.ok().and_then(|r| r.ok()).unwrap_or(0);
            let found = head[..n].starts_with(b"GET /update/status ") || head[..n].starts_with(b"GET / ");
            let (code, body) = if found { ("200 OK", body.as_str()) } else { ("404 Not Found", "{}") };
            let answer = format!(
                "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = tcp.write_all(answer.as_bytes()).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_with_another_hash_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("ror-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("program");
        std::fs::write(&target, "old").unwrap();
        let release = |digest: &str| Release {
            version: "9.9.9".into(),
            assets: json!([{"name": asset_name(), "digest": digest, "browser_download_url": "http://127.0.0.1:9/x"}]),
        };
        assert!(install(&release(""), &target).await.unwrap_err().contains("no hash"));
        // Plain HTTP is refused before anything is asked.
        assert!(install(&release(&format!("sha256:{}", "0".repeat(64))), &target).await.is_err());
        assert!(install(&Release { version: "9.9.9".into(), assets: json!([]) }, &target).await.unwrap_err().contains("has no"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        std::fs::write(sibling(&target, ".new"), "new").unwrap();
        swap(&target, &sibling(&target, ".new")).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
