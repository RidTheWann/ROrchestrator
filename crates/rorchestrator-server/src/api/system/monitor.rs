//! Supervision of tunnels started by this gateway.

use super::tunnel::{PORT, lock};
use super::{cloudflared, tailscale};
use futures_util::future::BoxFuture;
use jsval::{Js, Value, env::now_ms, re};
use rorchestrator_db::connections::cleanup_provider_connections;
use rorchestrator_db::settings::get_settings;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

const COOLDOWN_MS: i64 = 120_000;
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(60);
const NETWORK_INTERVAL: Duration = Duration::from_secs(5);
/// Time for DHCP and DNS after a change of network.
const SETTLE: Duration = Duration::from_millis(2500);

/// Once at start-up; `port` is the one the server listens on.
pub fn start(port: u16) {
    let _ = PORT.set(port);
    tokio::spawn(async {
        // The first requests come first.
        sleep(Duration::from_secs(3)).await;
        if let Err(e) = cleanup_provider_connections() {
            tracing::error!("[InitApp] cannot clean up connections: {e}");
        }
        let settings = settings();
        if settings.at("tunnelEnabled").truthy() {
            tokio::spawn(restart_tunnel("startup"));
            tokio::spawn(cloudflared::ensure_binary());
        }
        if settings.at("tailscaleEnabled").truthy() {
            tokio::spawn(restart_tailscale("startup"));
        }
        configure();
    });
}

fn settings() -> Value {
    get_settings().inspect_err(|e| tracing::error!("cannot read settings: {e}")).unwrap_or_default()
}

/// The watchdog waits between tries; one-time events do not.
fn is_forced(reason: &str) -> bool {
    matches!(reason, "startup" | "netchange" | "sleep" | "sleep+netchange" | "online" | "unexpected-exit")
}

async fn is_online() -> bool {
    let connect = tokio::net::TcpStream::connect((IpAddr::from([1, 1, 1, 1]), 443));
    matches!(timeout(Duration::from_secs(3), connect).await, Ok(Ok(_)))
}

/// Boxed: the exit of the process this starts leads back here.
pub fn restart_tunnel(reason: &'static str) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let last = {
            let service = lock(&cloudflared::SERVICE);
            if service.is_cancelled() || service.starting {
                return;
            }
            service.last_restart_at
        };
        // A live cloudflared reconnects by itself and keeps its address.
        if !settings().at("tunnelEnabled").truthy()
            || cloudflared::is_running()
            || (!is_forced(reason) && now_ms() - last < COOLDOWN_MS)
            || !is_online().await
        {
            return;
        }
        tracing::info!("[Tunnel] safeRestart ({reason})");
        match cloudflared::enable().await {
            Ok(_) => lock(&cloudflared::SERVICE).last_restart_at = now_ms(),
            Err(e) => tracing::warn!("[Tunnel] restart failed: {e}"),
        }
    })
}

async fn restart_tailscale(reason: &'static str) {
    let (last, port) = {
        let service = lock(&tailscale::SERVICE);
        if service.is_cancelled() || service.starting {
            return;
        }
        (service.last_restart_at, service.local_port)
    };
    if !settings().at("tailscaleEnabled").truthy() {
        return;
    }
    let running = if reason == "startup" { tailscale::is_running_now().await } else { tailscale::is_running() };
    if running {
        return;
    }
    let restarted = || lock(&tailscale::SERVICE).last_restart_at = now_ms();
    // Only the funnel is gone: the daemon and its login stay.
    if let Some(port) = port
        && tailscale::is_daemon_alive().await
    {
        match tailscale::reopen_funnel(port).await {
            Ok(()) => restarted(),
            Err(e) => tracing::warn!("[Tailscale] funnel recovery failed: {e}"),
        }
        return;
    }
    if (!is_forced(reason) && now_ms() - last < COOLDOWN_MS) || !is_online().await {
        return;
    }
    tracing::info!("[Tailscale] safeRestart ({reason})");
    match tailscale::enable().await {
        Ok(_) => restarted(),
        Err(e) => tracing::warn!("[Tailscale] restart failed: {e}"),
    }
}

fn restart_both(reason: &'static str) {
    tokio::spawn(restart_tunnel(reason));
    tokio::spawn(restart_tailscale(reason));
}

/// Watches while a tunnel is on.
pub fn configure() {
    static TASKS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
    let Ok(settings) = get_settings() else { return };
    let mut tasks = lock(&TASKS);
    if !settings.at("tunnelEnabled").truthy() && !settings.at("tailscaleEnabled").truthy() {
        tasks.drain(..).for_each(|task| task.abort());
    } else if tasks.is_empty() {
        tasks.push(tokio::spawn(watchdog()));
        tasks.push(tokio::spawn(watch_network()));
    }
}

async fn ticks(every: Duration) -> tokio::time::Interval {
    let mut ticks = interval(every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks.tick().await;
    ticks
}

async fn watchdog() {
    let mut ticks = ticks(WATCHDOG_INTERVAL).await;
    loop {
        ticks.tick().await;
        restart_both("watchdog");
    }
}

/// The addresses of real interfaces: virtual ones come and go by themselves.
fn addresses() -> Vec<String> {
    let mut out: Vec<String> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .filter(|i| !i.is_loopback() && i.ip().is_ipv4())
        .filter(|i| !re!("^(utun|awdl|llw|anpi|bridge|gif|stf|ipsec|ap|tun|tap|vmnet|veth|docker)", "i").test(&i.name))
        .map(|i| format!("{}:{}", i.name, i.ip()))
        .collect();
    out.sort();
    out
}

/// Notices a new address, a wake-up from sleep and the internet coming back.
async fn watch_network() {
    let mut known = addresses();
    let mut last_tick = now_ms();
    let mut was_online = true;
    let mut ticks = ticks(NETWORK_INTERVAL).await;
    loop {
        ticks.tick().await;
        let now = now_ms();
        let slept = now - last_tick > NETWORK_INTERVAL.as_millis() as i64 * 6;
        last_tick = now;
        let current = addresses();
        let moved = current != known;
        known = current;
        let back = !was_online;
        was_online = is_online().await;
        let reason = match (back, slept, moved) {
            (true, _, _) => "online",
            (_, true, true) => "sleep+netchange",
            (_, true, _) => "sleep",
            (_, _, true) => "netchange",
            _ => continue,
        };
        if was_online {
            sleep(SETTLE).await;
            restart_both(reason);
        }
    }
}
