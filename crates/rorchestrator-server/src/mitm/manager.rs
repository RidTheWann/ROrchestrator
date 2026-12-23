//! Turning the feature on and off (`src/mitm/manager.js`). Unlike the JS nothing
//! starts by itself, the sudo password is only kept in memory, and every change
//! to the computer is undone when the server stops.

use super::ca::{self, Ca, Installed};
use super::proxy::{self, Config, Upstream};
use super::system::{self, Cmd, Helper, Os, Owner, Privilege, System};
use super::tools::{TOOLS, Tool, tool};
use super::hosts;
use http::StatusCode;
use jsval::{Js, JsMut, Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use zeroize::Zeroizing;

type Password = Zeroizing<String>;

#[derive(Default)]
pub struct Failure {
    pub status: StatusCode,
    pub message: String,
    /// Who has port 443.
    pub owner: Option<Owner>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure { status: StatusCode::INTERNAL_SERVER_ERROR, message, owner: None }
    }
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Failure {
    Failure { status, message: message.into(), owner: None }
}

pub struct Start {
    /// The gateway, without a slash at the end.
    pub router: String,
    pub api_key: Password,
    pub password: Option<Password>,
    /// End this process if it is the one on port 443.
    pub end_pid: Option<u32>,
}

struct Active {
    // Dropped in this order: the port goes last.
    _proxy: proxy::Running,
    helper: Option<Box<dyn Helper>>,
    enabled: Arc<RwLock<HashSet<&'static str>>>,
}

#[derive(Default)]
struct State {
    active: Option<Active>,
    password: Option<Password>,
    /// The server is ending.
    closing: bool,
}

pub struct Manager {
    system: Box<dyn System>,
    /// Instead of `mitm-proxy` in the data directory. `mitm` is that of the JS,
    /// whose certificate authority may still be in use.
    dir: Option<PathBuf>,
    aliases: fn(&str) -> Value,
    state: Mutex<State>,
}

/// Every method blocks while programs run: call them on a blocking thread.
impl Manager {
    pub fn new(system: Box<dyn System>, dir: Option<PathBuf>, aliases: fn(&str) -> Value) -> Self {
        Manager { system, dir, aliases, state: Mutex::default() }
    }

    fn dir(&self) -> PathBuf {
        self.dir.clone().unwrap_or_else(|| rorchestrator_db::data_dir::data_dir().join("mitm-proxy"))
    }

    /// The state, without a proxy whose helper is gone. That one has restored
    /// the hosts file itself.
    fn lock(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let dead = |a: &mut Active| a.helper.as_mut().is_some_and(|h| !h.is_alive());
        if state.active.as_mut().is_some_and(dead) {
            tracing::error!("[MITM] the helper for port 443 ended");
            state.active = None;
            self.forget_run();
        }
        state
    }

    fn run_all(&self, cmds: impl IntoIterator<Item = Cmd>, password: Option<&Password>) -> Result<(), String> {
        for cmd in cmds {
            if let Err(e) = self.system.run(&cmd, password.map(|p| p.as_str())) {
                if !cmd.optional {
                    return Err(e);
                }
                tracing::debug!("[MITM] {}: {e}", cmd.program);
            }
        }
        Ok(())
    }

    /// Makes sure that commands can run with administrator rights, and keeps a
    /// password that works until the server ends.
    fn authorize(&self, state: &mut State, password: Option<Password>, what: &str) -> Result<(), Failure> {
        match self.system.privilege() {
            Privilege::Own | Privilege::Sudo => return Ok(()),
            Privilege::SudoPassword => {}
            Privilege::Missing if self.system.os() == Os::Windows => {
                let message = "Administrator required — restart ROrchestrator as Administrator";
                return Err(refuse(StatusCode::FORBIDDEN, message));
            }
            Privilege::Missing => {
                return Err(refuse(StatusCode::FORBIDDEN, format!("Root or sudo password required to {what}")));
            }
        }
        let Some(password) = password.filter(|p| !p.is_empty()).or_else(|| state.password.take()) else {
            return Err(refuse(StatusCode::BAD_REQUEST, "Missing sudoPassword"));
        };
        state.password = None;
        let checked = self.system.run(&system::check_password(), Some(&password));
        checked.map_err(|e| refuse(StatusCode::BAD_REQUEST, e))?;
        state.password = Some(password);
        Ok(())
    }

    // ---- the hosts file ----

    fn read_hosts(&self) -> Result<Vec<u8>, String> {
        let file = self.system.hosts_file();
        self.system.read(&file).map_err(|e| format!("Cannot read {}: {e}", file.display()))
    }

    /// Replaces the hosts file, checks it, and puts the old one back otherwise.
    fn write_hosts(&self, old: &[u8], new: &[u8], password: Option<&Password>) -> Result<(), String> {
        if old == new {
            return Ok(());
        }
        let result = self.put_hosts(new, password).and_then(|()| {
            if self.read_hosts()? == new { Ok(()) } else { Err("it has other content than was written".into()) }
        });
        if let Err(e) = result {
            if self.read_hosts().is_ok_and(|now| now != old) {
                let _ = self.put_hosts(old, password);
            }
            return Err(format!("Cannot change {}: {e}", self.system.hosts_file().display()));
        }
        self.run_all(system::flush_dns(self.system.os()), password)
    }

    fn put_hosts(&self, content: &[u8], password: Option<&Password>) -> Result<(), String> {
        let file = self.system.hosts_file();
        if self.system.os() == Os::Windows {
            return self.system.write(&file, content).map_err(|e| e.to_string());
        }
        let prepared = self.dir().join("hosts.new");
        ca::save(&prepared, content)?;
        let result = self.run_all([system::copy_hosts(&prepared, &file)], password);
        let _ = std::fs::remove_file(prepared);
        result
    }

    /// Takes all lines of this installation out of the hosts file.
    fn restore_hosts(&self, id: &str, password: Option<&Password>) -> Result<(), String> {
        let before = self.dir().join("hosts.before");
        let content = self.read_hosts()?;
        let saved = std::fs::read(&before).ok();
        self.write_hosts(&content, &hosts::repair(&content, id, saved.as_deref()), password)?;
        let _ = std::fs::remove_file(before);
        Ok(())
    }

    fn has_leftovers(&self, info: &Installed) -> bool {
        self.dir().join("hosts.before").exists()
            || self.read_hosts().is_ok_and(|content| hosts::has_ours(&content, &info.id))
    }

    // ---- which server has it ----

    fn forget_run(&self) {
        let _ = std::fs::remove_file(self.dir().join("run.json"));
    }

    /// Another running server that uses this directory.
    fn other_server(&self) -> Option<u32> {
        let run = jsval::parse(&std::fs::read_to_string(self.dir().join("run.json")).ok()?)?;
        let pid = u32::try_from(run.at("pid").as_u64()?).ok()?;
        (pid != std::process::id() && self.system.runs(pid, run.at("name").non_empty()?)).then_some(pid)
    }

    fn note_run(&self) -> Result<(), String> {
        let exe = std::env::current_exe().ok();
        let name = exe.as_deref().and_then(|e| e.file_name()).map(|n| n.to_string_lossy().into_owned());
        let run = json!({"pid": std::process::id(), "name": name.unwrap_or_default()});
        ca::save(&self.dir().join("run.json"), jsval::stringify(&run))
    }

    // ---- actions ----

    pub fn start(&self, options: Start) -> Result<(), Failure> {
        let mut state = self.lock();
        if state.closing {
            return Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "ROrchestrator is shutting down"));
        }
        if state.active.is_some() {
            return Err(refuse(StatusCode::CONFLICT, "MITM server is already running"));
        }
        if let Some(pid) = self.other_server() {
            let message = format!("Another ROrchestrator runs the MITM server (PID {pid}). Stop it there first.");
            return Err(refuse(StatusCode::CONFLICT, message));
        }
        self.authorize(&mut state, options.password, "start MITM")?;
        let password = state.password.clone();
        let password = password.as_ref();
        self.free_port(options.end_pid, password)?;

        let dir = self.dir();
        let old = Installed::read(&dir);
        if let Some(old) = &old {
            self.restore_hosts(&old.id, password)?;
        }
        let ca = match Ca::load(&dir) {
            Some(ca) => ca,
            None => {
                if let Some(old) = old.filter(|old| system::is_trusted(&*self.system, old)) {
                    self.run_all(system::untrust(&*self.system, &old), password)?;
                }
                Ca::create(&*self.system, &dir)?
            }
        };
        let info = ca.info.clone();
        let was_trusted = system::is_trusted(&*self.system, &info);
        let started = self.trust(&info, was_trusted, password).and_then(|()| {
            self.note_run()?;
            self.set_node_ca(&info, password)?;
            let port = self.system.listen(password.map(|p| p.as_str()), &info.id)?;
            let enabled = Arc::<RwLock<HashSet<&'static str>>>::default();
            let config = Config {
                ca,
                upstream: self.upstream(&info),
                router: options.router,
                api_key: options.api_key,
                enabled: enabled.clone(),
                aliases: self.aliases,
            };
            Ok(Active { _proxy: proxy::start(port.listener, config)?, helper: port.helper, enabled })
        });
        match started {
            Ok(active) => state.active = Some(active),
            Err(e) => {
                self.unset_node_ca(&info, password);
                self.forget_run();
                if !was_trusted && system::is_trusted(&*self.system, &info) {
                    let _ = self.run_all(system::untrust(&*self.system, &info), password);
                }
                return Err(format!("MITM server failed to start. {e}").into());
            }
        }
        tracing::info!("[MITM] started on 127.0.0.1:443");
        Ok(())
    }

    fn free_port(&self, end_pid: Option<u32>, password: Option<&Password>) -> Result<(), Failure> {
        let Some(owner) = system::port_owner(&*self.system) else { return Ok(()) };
        // 4: the kernel of Windows, which cannot be ended.
        if end_pid != Some(owner.pid) || owner.pid <= 4 {
            let message = format!("Port 443 is already in use by \"{}\" (PID {}).", owner.name, owner.pid);
            return Err(Failure { status: StatusCode::CONFLICT, message, owner: Some(owner) });
        }
        self.run_all([system::end_process(self.system.os(), owner.pid)], password)?;
        std::thread::sleep(std::time::Duration::from_millis(800));
        Ok(())
    }

    fn trust(&self, info: &Installed, was_trusted: bool, password: Option<&Password>) -> Result<(), String> {
        if was_trusted {
            return Ok(());
        }
        let failed = |e: String| format!("Failed to trust certificate: {e}");
        self.run_all(system::trust(&*self.system, info), password).map_err(failed)?;
        if system::is_trusted(&*self.system, info) { Ok(()) } else { Err(failed("the system did not accept it".into())) }
    }

    /// Node reads one file of extra certificates. One the user chose stays.
    fn set_node_ca(&self, info: &Installed, password: Option<&Password>) -> Result<(), String> {
        match system::node_ca(&*self.system) {
            None => self.run_all(system::set_node_ca(self.system.os(), &info.file.to_string_lossy()), password),
            Some(_) => Ok(()),
        }
    }

    fn unset_node_ca(&self, info: &Installed, password: Option<&Password>) {
        if system::node_ca(&*self.system).is_some_and(|file| file == info.file.to_string_lossy()) {
            let _ = self.run_all(system::unset_node_ca(self.system.os()), password);
        }
    }

    fn upstream(&self, info: &Installed) -> Upstream {
        // Extra authorities of the user, such as that of a company, but not our own.
        let own = std::env::var(system::NODE_CA).is_ok_and(|file| file == info.file.to_string_lossy());
        Upstream {
            resolve: |host| Box::pin(async move { rorchestrator_exec::http::resolve_real_ip(&host).await }),
            port: 443,
            roots: if own { Vec::new() } else { rorchestrator_exec::http::EXTRA_CA.clone() },
        }
    }

    /// Undoes everything but the certificate, and that too when asked. The proxy
    /// goes on when the hosts file cannot be restored, as programs still need it then.
    pub fn stop(&self, password: Option<Password>, remove_certificate: bool) -> Result<(), Failure> {
        let mut state = self.lock();
        let Some(info) = Installed::read(&self.dir()) else {
            state.active = None;
            return Ok(());
        };
        if self.has_leftovers(&info) || remove_certificate {
            self.authorize(&mut state, password, "stop MITM")?;
        }
        let password = state.password.clone();
        let password = password.as_ref();
        self.restore_hosts(&info.id, password)?;
        self.unset_node_ca(&info, password);
        if state.active.take().is_some() {
            tracing::info!("[MITM] stopped");
        }
        self.forget_run();
        if remove_certificate {
            self.remove_authority(&info, password)?;
        }
        Ok(())
    }

    fn remove_authority(&self, info: &Installed, password: Option<&Password>) -> Result<(), String> {
        if system::is_trusted(&*self.system, info) {
            self.run_all(system::untrust(&*self.system, info), password)
                .map_err(|e| format!("Failed to uninstall certificate: {e}"))?;
        }
        ca::forget(&self.dir());
        Ok(())
    }

    fn find_tool(id: &str) -> Result<&'static Tool, Failure> {
        // The handler of the JS answers every chat of Cursor with this.
        let message =
            if id == "cursor" { "Cursor MITM support is coming soon.".into() } else { format!("Unknown tool: {id}") };
        tool(id).ok_or_else(|| refuse(StatusCode::BAD_REQUEST, message))
    }

    /// Sends the hosts of a tool to the proxy.
    pub fn enable(&self, id: &str, password: Option<Password>) -> Result<(), Failure> {
        let tool = Self::find_tool(id)?;
        let mut state = self.lock();
        let Some((active, info)) = state.active.as_ref().zip(Installed::read(&self.dir())) else {
            return Err(refuse(StatusCode::CONFLICT, "MITM server is not running. Start the server first."));
        };
        let enabled = active.enabled.clone();
        self.authorize(&mut state, password, "modify DNS")?;
        let content = self.read_hosts()?;
        let new = hosts::add(&content, &info.id, tool.hosts).map_err(|e| refuse(StatusCode::CONFLICT, e))?;
        if !hosts::has_ours(&content, &info.id) && new != content {
            ca::save(&self.dir().join("hosts.before"), &content)?;
        }
        let set = |on: bool| {
            let mut all = enabled.write().unwrap_or_else(PoisonError::into_inner);
            if on { all.insert(tool.id) } else { all.remove(tool.id) };
        };
        set(true);
        if let Err(e) = self.write_hosts(&content, &new, state.password.as_ref()) {
            set(false);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn disable(&self, id: &str, password: Option<Password>) -> Result<(), Failure> {
        let tool = Self::find_tool(id)?;
        let mut state = self.lock();
        let Some(info) = Installed::read(&self.dir()) else { return Ok(()) };
        self.authorize(&mut state, password, "modify DNS")?;
        let content = self.read_hosts()?;
        let new = hosts::remove(&content, &info.id, Some(tool.hosts));
        self.write_hosts(&content, &new, state.password.as_ref())?;
        if !hosts::has_ours(&new, &info.id) {
            let _ = std::fs::remove_file(self.dir().join("hosts.before"));
        }
        if let Some(active) = &state.active {
            active.enabled.write().unwrap_or_else(PoisonError::into_inner).remove(tool.id);
        }
        Ok(())
    }

    pub fn trust_certificate(&self, password: Option<Password>) -> Result<(), Failure> {
        let mut state = self.lock();
        let Some(info) = Installed::read(&self.dir()) else {
            let message = "Root CA not found. Start server first to generate it.";
            return Err(refuse(StatusCode::CONFLICT, message));
        };
        self.authorize(&mut state, password, "trust the certificate")?;
        Ok(self.trust(&info, system::is_trusted(&*self.system, &info), state.password.as_ref())?)
    }

    /// Cleans up after a server that ended without doing so, as far as that
    /// works without asking anyone. The dashboard offers the rest.
    pub fn recover(&self) {
        let state = self.lock();
        let Some(info) = Installed::read(&self.dir()) else { return };
        if state.active.is_some() || self.other_server().is_some() {
            return;
        }
        if self.dir().join("run.json").exists() {
            self.unset_node_ca(&info, None);
            self.forget_run();
        }
        if !self.has_leftovers(&info) {
            return;
        }
        let result = match self.system.privilege() {
            Privilege::Own | Privilege::Sudo => self.restore_hosts(&info.id, None),
            _ => Err("administrator rights are needed. Open MITM Proxy in the dashboard".into()),
        };
        match result {
            Ok(()) => tracing::info!("[MITM] restored the hosts file after an unclean end"),
            Err(e) => tracing::warn!("[MITM] the hosts file still redirects hosts of the last run: {e}"),
        }
    }

    /// For the end of the server. Nothing can be started afterwards.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closing = true;
        let running = state.active.is_some();
        drop(state);
        if running && let Err(e) = self.stop(None, false) {
            tracing::error!("[MITM] cannot clean up: {}", e.message);
        }
    }

    // ---- status ----

    fn active_tools(&self, state: &State) -> Vec<&'static str> {
        let Some(active) = &state.active else { return Vec::new() };
        let content = self.read_hosts().unwrap_or_default();
        let on = active.enabled.read().unwrap_or_else(PoisonError::into_inner);
        let here = |t: &Tool| t.hosts.iter().all(|h| hosts::address(&content, h).is_some_and(|ip| ip.is_loopback()));
        TOOLS.iter().filter(|t| on.contains(t.id) && here(t)).map(|t| t.id).collect()
    }

    pub fn is_active(&self, id: &str) -> bool {
        self.active_tools(&self.lock()).contains(&id)
    }

    pub fn status(&self) -> Value {
        let state = self.lock();
        let (os, privilege) = (self.system.os(), self.system.privilege());
        let info = Installed::read(&self.dir());
        let on = self.active_tools(&state);
        let mut dns = json!({});
        for t in &TOOLS {
            dns.set(t.id, on.contains(&t.id));
        }
        let running = state.active.is_some();
        let trusted = info.as_ref().is_some_and(|i| system::is_trusted(&*self.system, i));
        json!({
            "running": running,
            "pid": if running { Value::from(std::process::id()) } else { Value::Null },
            "certExists": info.is_some(),
            "certTrusted": trusted,
            "dnsStatus": dns,
            "hasCachedPassword": state.password.is_some(),
            "isWin": os == Os::Windows,
            "needsSudoPassword": privilege == Privilege::SudoPassword && state.password.is_none(),
            "isAdmin": privilege == Privilege::Own,
            "canElevate": privilege != Privilege::Missing,
            "leftovers": !running && info.as_ref().is_some_and(|i| self.has_leftovers(i)),
            "changes": self.changes(os, info.unwrap_or_else(|| Installed::planned(&self.dir())), trusted),
        })
    }

    /// What starting changes on this computer, for the dashboard to show first.
    fn changes(&self, os: Os, info: Installed, trusted: bool) -> Value {
        let shown = |cmds: Vec<Cmd>| cmds.iter().map(|c| c.shown(os)).collect::<Vec<_>>();
        let node = system::node_ca(&*self.system);
        let own_node = node.as_deref().is_none_or(|file| file == info.file.to_string_lossy());
        json!({
            "certificate": info.name(),
            "certificateFile": info.file.to_string_lossy(),
            "hostsFile": self.system.hosts_file().to_string_lossy(),
            "trust": if trusted { Vec::new() } else { shown(system::trust(&*self.system, &info)) },
            "untrust": shown(system::untrust(&*self.system, &info)),
            "nodeCa": system::set_node_ca(os, &info.file.to_string_lossy()).filter(|_| own_node).map(|c| c.shown(os)),
            "otherNodeCa": node.filter(|_| !own_node),
        })
    }
}
