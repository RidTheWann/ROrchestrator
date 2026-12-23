//! What both tunnels share (`lib/tunnel/shared/*`, `*/healthCheck.js`) and
//! their routes (`api/tunnel/*`).

use super::{cloudflared, monitor, reply, tailscale, to_the_end};
use axum::response::Response;
use http::StatusCode;
use jsval::{Js, JsMut, Value, env, json, stringify_pretty};
use rorchestrator_db::data_dir::data_dir;
use rorchestrator_db::settings::get_settings;
use rorchestrator_exec::http::{Request, fetch};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

/// The port this server listens on. The JS always opens 20128 to the internet,
/// even when something else listens there.
pub static PORT: OnceLock<u16> = OnceLock::new();

pub fn port() -> u16 {
    PORT.get().copied().unwrap_or(20128)
}

pub fn dir() -> PathBuf {
    data_dir().join("tunnel")
}

/// `{ shortId, tunnelUrl }`, `null` when there is none.
pub fn load_state() -> Value {
    std::fs::read_to_string(dir().join("state.json")).ok().and_then(|s| jsval::parse(&s)).unwrap_or_default()
}

pub fn save_state(short_id: &Value, tunnel_url: Option<&str>) -> Result<(), String> {
    let state = stringify_pretty(&json!({"shortId": short_id, "tunnelUrl": tunnel_url}), 2);
    std::fs::create_dir_all(dir())
        .and_then(|()| std::fs::write(dir().join("state.json"), state))
        .map_err(|e| e.to_string())
}

/// The id in the public address and tailscale host name, kept over restarts.
pub fn short_id() -> String {
    const CHARS: &[u8] = b"abcdefghijklmnpqrstuvwxyz23456789";
    let random = || (0..6).filter_map(|_| CHARS.get((env::random() * CHARS.len() as f64) as usize)).map(|c| char::from(*c));
    load_state().at("shortId").non_empty().map_or_else(|| random().collect(), str::to_string)
}

/// One of the two tunnels, as far as `initializeApp.js` looks into it.
#[derive(Default)]
pub struct Service {
    /// Set by "disable": stops the enable it belongs to, and automatic restarts.
    pub cancelled: Arc<AtomicBool>,
    pub starting: bool,
    pub last_restart_at: i64,
    pub local_port: Option<u16>,
}

impl Service {
    /// The start of an enable; its cancel token. An older one that still runs
    /// is over: the JS lets it write its dead address over the new one.
    pub fn begin(&mut self, port: u16) -> Arc<AtomicBool> {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancelled = Arc::default();
        self.local_port = Some(port);
        self.starting = true;
        self.cancelled.clone()
    }

    /// The end of that enable, unless a newer one has taken over.
    pub fn end(&mut self, token: &Arc<AtomicBool>) {
        if Arc::ptr_eq(&self.cancelled, token) {
            self.starting = false;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Public resolvers first, since the system's may remember that the name did
/// not exist a moment ago.
async fn resolves(host: &str, limit: Duration) -> bool {
    use hickory_resolver::TokioResolver;
    use hickory_resolver::config::{NameServerConfigGroup, ResolverConfig};
    static PUBLIC: LazyLock<TokioResolver> = LazyLock::new(|| {
        let servers = [IpAddr::from([1, 1, 1, 1]), IpAddr::from([1, 0, 0, 1]), IpAddr::from([8, 8, 8, 8])];
        let servers = NameServerConfigGroup::from_ips_clear(&servers, 53, true);
        let mut resolver =
            TokioResolver::builder_with_config(ResolverConfig::from_parts(None, vec![], servers), Default::default());
        // No answer is remembered: the name is polled until it exists.
        resolver.options_mut().cache_size = 0;
        resolver.build()
    });
    if matches!(timeout(limit, PUBLIC.ipv4_lookup(format!("{host}."))).await, Ok(Ok(_))) {
        return true;
    }
    let found = timeout(limit, tokio::net::lookup_host((host, 443))).await;
    found.is_ok_and(|found| found.is_ok_and(|mut list| list.any(|a| a.is_ipv4())))
}

/// How long one probe and all of them may take.
#[derive(Clone, Copy)]
pub struct Health {
    pub fetch: Duration,
    pub dns: Duration,
    pub total: Duration,
}

/// Whether this server answers at a public address.
pub async fn is_alive(url: &str, limits: Health) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    let Some(host) = parsed.host_str() else { return false };
    if !resolves(host, limits.dns).await {
        return false;
    }
    let health = fetch(Request::get(format!("{url}/api/health"), json!({})), &Value::Null);
    matches!(timeout(limits.fetch, health).await, Ok(Ok(res)) if res.ok())
}

pub async fn wait_for_health(url: &str, cancelled: &AtomicBool, limits: Health) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < limits.total {
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        if is_alive(url, limits).await {
            return Ok(());
        }
        sleep(Duration::from_secs(2)).await;
    }
    Err(format!("{HEALTH_TIMEOUT} after {}ms", limits.total.as_millis()))
}

pub const HEALTH_TIMEOUT: &str = "Health check timeout";

/// Then looks after what is on.
async fn change(work: impl Future<Output = Result<Value, String>> + Send + 'static) -> Result<Value, String> {
    to_the_end(async {
        let result = work.await?;
        monitor::configure();
        Ok(result)
    })
    .await
}

pub async fn enable() -> Response {
    let result = change(cloudflared::enable()).await;
    if result.is_ok() {
        // The new name still has to spread through Cloudflare's DNS.
        sleep(Duration::from_secs(8)).await;
    }
    reply(result)
}

pub async fn disable() -> Response {
    reply(change(cloudflared::disable()).await)
}

pub async fn tailscale_enable() -> Response {
    reply(change(tailscale::enable()).await)
}

pub async fn tailscale_disable() -> Response {
    reply(change(tailscale::disable()).await)
}

/// The dashboard polls this; probes are kept for a moment.
pub async fn status() -> Response {
    static PROBES: Mutex<(i64, Value)> = Mutex::new((0, Value::Null));
    let (at, mut probes) = lock(&PROBES).clone();
    if probes.is_null() || env::now_ms() - at >= 3000 {
        let settings = match get_settings() {
            Ok(s) => s,
            Err(e) => return reply(Err(e.to_string())),
        };
        probes = json!({"tunnel": cloudflared::status(&settings), "tailscale": tailscale::status(&settings)});
        *lock(&PROBES) = (env::now_ms(), probes.clone());
    }
    probes.set("download", cloudflared::download_status());
    crate::json(StatusCode::OK, &probes)
}
