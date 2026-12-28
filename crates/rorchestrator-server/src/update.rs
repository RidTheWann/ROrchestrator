//! Updates of the program itself, from the releases of this fork. Nothing is installed without a
//! click. The new file is loaded and checked while the program goes on working: its hash has to be
//! the one that GitHub states for it. Only then does the program end, and starts again as the new one.

use jsval::{Js, JsMut, Value, env::now_ms, json};
use rorchestrator_exec::http::{Request, fetch};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const RELEASES: &str = "https://github.com/RidTheWann/ROrchestrator/releases";
const LATEST: &str = "https://api.github.com/repos/RidTheWann/ROrchestrator/releases/latest";
const MAX_BYTES: u64 = 300 << 20;
const FRESH_MS: i64 = 3_600_000;
/// How long an update waits for the agent to finish.
const PATIENCE: Duration = Duration::from_secs(600);

type Result<T> = std::result::Result<T, String>;

/// What the desktop program has to start once it has ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Next {
    /// The installer of Windows, with what makes it install without questions and open the program.
    Installer(PathBuf),
    /// The same as an `.msi`.
    Package(PathBuf),
    /// The program itself, which was replaced already.
    Program(PathBuf),
}

/// Set by the desktop program: ends it, and starts what it is given.
pub static ON_UPDATE: OnceLock<Box<dyn Fn(Next) + Send + Sync>> = OnceLock::new();
/// Set when the server ends to come back as the new program.
static RESTART: OnceLock<PathBuf> = OnceLock::new();

#[derive(Clone)]
pub struct Release {
    pub version: String,
    /// What is new, as Markdown.
    pub notes: String,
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
    let notes = info.at("body").text().chars().take(20_000).collect();
    Ok(Release { version: version.into(), notes, assets: info.at("assets").clone() })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The latest release, asked for once an hour at most.
pub async fn known() -> Option<Release> {
    static LATEST: Mutex<Option<(Release, i64)>> = Mutex::new(None);
    let kept = lock(&LATEST).clone();
    if let Some((release, at)) = kept
        && now_ms() - at < FRESH_MS
    {
        return Some(release);
    }
    let release = tokio::time::timeout(Duration::from_secs(4), latest()).await.ok()?.ok()?;
    *lock(&LATEST) = Some((release.clone(), now_ms()));
    Some(release)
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

/// Loads the file `name` of the release to `dest`, and only keeps it when it is the right one.
async fn load(release: &Release, name: &str, dest: &Path, tell: &(dyn Fn(u64, u64) + Sync)) -> Result<()> {
    let asset = release.assets.items().iter().find(|a| a.at("name").eq_str(name));
    let asset = asset.ok_or_else(|| format!("Release {} has no {name}. See {RELEASES}", release.version))?;
    let digest = asset.at("digest").text().strip_prefix("sha256:").filter(|d| d.len() == 64);
    let digest = digest.ok_or("GitHub states no hash for the file")?.to_lowercase();
    let size = asset.at("size").as_u64().unwrap_or(0);
    let done = download(asset.at("browser_download_url").text(), dest, &digest, &|n| tell(n, size)).await;
    if done.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    done
}

/// Loads the server program of the release beside `target`, where [`swap`] takes it from.
async fn prepare(release: &Release, target: &Path, tell: &(dyn Fn(u64, u64) + Sync)) -> Result<()> {
    let new = sibling(target, ".new");
    load(release, &asset_name(), &new, tell).await?;
    let done = async {
        let check = tokio::process::Command::new(&new).arg("--version").kill_on_drop(true).output();
        let check = tokio::time::timeout(Duration::from_secs(20), check).await;
        let answer = check.map_err(|_| "The new program does not answer")?.map_err(|e| format!("The new program does not start: {e}"))?;
        if String::from_utf8_lossy(&answer.stdout).trim() != release.version {
            return Err("The new program is not the announced version".into());
        }
        Ok(())
    };
    let done = done.await;
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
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
    // Windows keeps the file of a program that still runs; the next update takes it away.
    let _ = std::fs::remove_file(&old);
    Ok(())
}

async fn download(url: &str, dest: &Path, digest: &str, tell: &(dyn Fn(u64) + Sync)) -> Result<()> {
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
        tell(size);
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
    prepare(&release, &target, &|_, _| {}).await?;
    swap(&target, &sibling(&target, ".new"))?;
    println!("Updated {current} → {}. Start rorchestrator again.", release.version);
    Ok(())
}

/// How this program is replaced.
#[derive(Debug, PartialEq)]
enum Way {
    Server(PathBuf),
    /// The name of the file in the release, and where it goes.
    AppImage(PathBuf),
    Setup,
    Msi,
}

/// Who may not be replaced is told what to do instead.
fn way() -> std::result::Result<Way, &'static str> {
    const BY_HAND: &str = "Download the new version and install it over this one. Your settings and chats stay.";
    let exe = std::env::current_exe().map_err(|_| BY_HAND)?;
    if ON_UPDATE.get().is_some() {
        if cfg!(all(windows, target_arch = "x86_64")) {
            // Only the setup program leaves this behind.
            return Ok(if exe.with_file_name("uninstall.exe").exists() { Way::Setup } else { Way::Msi });
        }
        let image = std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_absolute() && p.is_file());
        return match image {
            Some(image) if cfg!(all(target_os = "linux", target_arch = "x86_64")) && replaceable(&image) => Ok(Way::AppImage(image)),
            _ => Err(BY_HAND),
        };
    }
    if Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists() {
        return Err("This runs in a container. Load the new image and start the container again.");
    }
    if !replaceable(&exe) {
        return Err("This user may not replace the program. Run “rorchestrator update” as the user who installed it, then start ROrchestrator again.");
    }
    Ok(Way::Server(exe))
}

/// Whether there can be a new file beside `target`.
fn replaceable(target: &Path) -> bool {
    let probe = sibling(target, ".new");
    let made = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&probe).is_ok();
    made && std::fs::remove_file(probe).is_ok()
}

/// How far the update is: `phase` is empty, `loading`, `waiting`, `installing` or `failed`.
static STATE: Mutex<Value> = Mutex::new(Value::Null);

fn step(phase: &str, more: &[(&str, Value)]) {
    let mut state = json!({"phase": phase});
    for (name, value) in more {
        state.set(name, value.clone());
    }
    *lock(&STATE) = state;
}

fn is_running() -> bool {
    !matches!(lock(&STATE).at("phase").text(), "" | "failed")
}

/// What the dashboard shows: the new version, how it gets here, and how far that is.
pub async fn state() -> Value {
    let mut out = json!({"current": env!("CARGO_PKG_VERSION"), "page": RELEASES});
    if !is_running()
        && let Some(release) = known().await
    {
        out.set("version", release.version.clone());
        out.set("newer", crate::api::manage::is_newer(&release.version, env!("CARGO_PKG_VERSION")));
        out.set("notes", release.notes);
        // Looking writes a file, so not while an update writes the same one.
        out.set("byHand", allowed().err().or_else(|| way().err().map(str::to_string)));
    }
    let state = lock(&STATE).clone();
    for (name, value) in state.as_object().into_iter().flatten() {
        out.set(name, value.clone());
    }
    out
}

/// Starts the update, or says why there is none.
pub fn start() -> Result<()> {
    allowed()?;
    {
        let mut state = lock(&STATE);
        if !matches!(state.at("phase").text(), "" | "failed") {
            return Ok(());
        }
        *state = json!({"phase": "loading", "percent": 0});
    }
    tokio::spawn(async {
        if let Err(e) = replace().await {
            tracing::warn!("[Update] {e}");
            step("failed", &[("error", e.into())]);
        }
    });
    Ok(())
}

async fn replace() -> Result<()> {
    let way = way()?;
    let release = latest().await?;
    if !crate::api::manage::is_newer(&release.version, env!("CARGO_PKG_VERSION")) {
        return Err("This is the latest version already".into());
    }
    let version = release.version.clone();
    let tell = |done: u64, size: u64| {
        let percent = (done * 100).checked_div(size).unwrap_or(0).min(100);
        step("loading", &[("percent", percent.into()), ("version", version.as_str().into())]);
    };
    let file = |ending: &str| format!("ROrchestrator_{}_{ending}", release.version);
    let kept = rorchestrator_db::data_dir::data_dir().join("update");
    let fetched = async |name: String| -> Result<PathBuf> {
        // Installers of earlier updates.
        let _ = std::fs::remove_dir_all(&kept);
        std::fs::create_dir_all(&kept).map_err(|e| format!("Cannot write to {}: {e}", kept.display()))?;
        let path = kept.join(&name);
        load(&release, &name, &path, &tell).await?;
        Ok(path)
    };
    let next = match &way {
        Way::Server(target) => {
            prepare(&release, target, &tell).await?;
            None
        }
        Way::AppImage(target) => {
            load(&release, &file("amd64.AppImage"), &sibling(target, ".new"), &tell).await?;
            Some(Next::Program(target.clone()))
        }
        Way::Setup => Some(Next::Installer(fetched(file("x64-setup.exe")).await?)),
        Way::Msi => Some(Next::Package(fetched(file("x64_en-US.msi")).await?)),
    };
    // What the agent does in a project would be cut off in the middle.
    let since = tokio::time::Instant::now();
    while crate::agent::is_busy() {
        step("waiting", &[("version", version.as_str().into())]);
        if since.elapsed() > PATIENCE {
            if let Way::Server(target) | Way::AppImage(target) = &way {
                let _ = std::fs::remove_file(sibling(target, ".new"));
            }
            return Err("The agent is still working. Update again when it has finished.".into());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    step("installing", &[("version", version.as_str().into())]);
    if let Way::Server(target) | Way::AppImage(target) = &way {
        swap(target, &sibling(target, ".new"))?;
    }
    // The page learns that it is time to wait for the new program.
    tokio::time::sleep(Duration::from_secs(1)).await;
    match (next, ON_UPDATE.get()) {
        (Some(next), Some(end)) => end(next),
        _ => {
            if let Way::Server(target) = way {
                let _ = RESTART.set(target);
            }
            crate::run::SHUTDOWN.notify_one();
        }
    }
    Ok(())
}

/// After the server has ended: goes on as the new program, if there is one. It keeps the terminal,
/// and for a service manager it is still the same process.
pub fn restart() -> Option<ExitCode> {
    let target = RESTART.get()?;
    let mut command = std::process::Command::new(target);
    command.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    let failed = std::os::unix::process::CommandExt::exec(&mut command);
    // Windows cannot replace a process: this one waits for the new one.
    #[cfg(not(unix))]
    let failed = match command.status() {
        Ok(status) => return Some(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE }),
        Err(e) => e,
    };
    eprintln!("The update is installed, but it does not start: {failed}. Start rorchestrator again.");
    Some(ExitCode::FAILURE)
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
            notes: String::new(),
            assets: json!([{"name": asset_name(), "digest": digest, "browser_download_url": "http://127.0.0.1:9/x"}]),
        };
        assert!(prepare(&release(""), &target, &|_, _| {}).await.unwrap_err().contains("no hash"));
        // Plain HTTP is refused before anything is asked.
        assert!(prepare(&release(&format!("sha256:{}", "0".repeat(64))), &target, &|_, _| {}).await.is_err());
        assert!(prepare(&Release { assets: json!([]), ..release("") }, &target, &|_, _| {}).await.unwrap_err().contains("has no"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        std::fs::write(sibling(&target, ".new"), "new").unwrap();
        swap(&target, &sibling(&target, ".new")).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
