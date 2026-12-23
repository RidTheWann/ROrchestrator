//! Everything the feature changes on the computer, and the exact commands for
//! it. Nothing outside this file touches the hosts file, the certificate store,
//! the environment of the user or port 443; tests use `fake.rs` instead.

use super::ca::Installed;
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Os {
    Windows,
    Mac,
    Linux,
}

/// How commands that need administrator rights can be run.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Privilege {
    /// The server itself has them (administrator, root).
    Own,
    /// `sudo` without a password.
    Sudo,
    /// `sudo` asks for a password.
    SudoPassword,
    Missing,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    /// Needs administrator rights.
    pub root: bool,
    /// Its failure is no reason to stop.
    pub optional: bool,
}

impl Cmd {
    fn new(program: impl Into<String>, args: &[&str]) -> Self {
        let args = args.iter().map(ToString::to_string).collect();
        Cmd { program: program.into(), args, root: false, optional: false }
    }

    fn root(mut self) -> Self {
        self.root = true;
        self
    }

    fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// Program and arguments. `-k` with a command makes sudo ask again and
    /// remember nothing, so the password line is always read by sudo itself.
    pub fn argv(&self, sudo: bool) -> (String, Vec<String>) {
        if !(sudo && self.root) {
            return (self.program.clone(), self.args.clone());
        }
        let mut args: Vec<String> = ["-k", "-S", "-p", "", "--", &self.program].map(String::from).to_vec();
        args.extend(self.args.iter().cloned());
        (SUDO.into(), args)
    }

    /// For the dashboard.
    pub fn shown(&self, os: Os) -> String {
        let quote = |s: &String| if s.contains(' ') { format!("\"{s}\"") } else { s.clone() };
        let sudo = (self.root && os != Os::Windows).then(|| "sudo".to_string());
        let program = Path::new(&self.program).file_name().map_or(self.program.clone(), |n| n.to_string_lossy().into());
        let program = program.rsplit('\\').next().unwrap_or_default().to_string();
        sudo.into_iter().chain([program]).chain(self.args.iter().map(quote)).collect::<Vec<_>>().join(" ")
    }
}

pub struct Owner {
    pub pid: u32,
    pub name: String,
}

/// The socket the proxy accepts on, and the helper that holds port 443 for it.
pub struct Port {
    pub listener: TcpListener,
    pub helper: Option<Box<dyn Helper>>,
}

/// Ends when dropped.
pub trait Helper: Send {
    fn is_alive(&mut self) -> bool;
}

pub trait System: Send + Sync {
    fn os(&self) -> Os;
    fn privilege(&self) -> Privilege;
    fn hosts_file(&self) -> PathBuf;
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// Writes a file of the system with the rights of the server.
    fn write(&self, path: &Path, content: &[u8]) -> io::Result<()>;
    fn exists(&self, path: &str) -> bool;
    /// Runs the command to its end and returns what it printed.
    fn run(&self, cmd: &Cmd, password: Option<&str>) -> Result<String, String>;
    /// Whether process `pid` is a running `name`.
    fn runs(&self, pid: u32, name: &str) -> bool;
    /// Makes a directory only the user can open.
    fn private_dir(&self, path: &Path) -> Result<(), String>;
    /// Accepts connections to 127.0.0.1:443. `id` is that of the lines in the hosts file.
    fn listen(&self, password: Option<&str>, id: &str) -> Result<Port, String>;
}

pub(super) const SUDO: &str = "/usr/bin/sudo";
const KEYCHAIN: &str = "/Library/Keychains/System.keychain";
pub const NODE_CA: &str = "NODE_EXTRA_CA_CERTS";

/// Full paths, so that nothing in `PATH` can take the place of these programs.
fn system32(name: &str) -> String {
    static ROOT: LazyLock<String> =
        LazyLock::new(|| std::env::var("SystemRoot").ok().filter(|r| !r.is_empty()).unwrap_or(r"C:\Windows".into()));
    format!(r"{}\System32\{name}.exe", *ROOT)
}

fn powershell(script: &str) -> Cmd {
    Cmd::new(system32(r"WindowsPowerShell\v1.0\powershell"), &["-NoProfile", "-NonInteractive", "-Command", script])
}

/// Where Linux distributions keep added authorities, and what reads them.
const ANCHORS: [(&str, &str, &[&str]); 4] = [
    ("/usr/local/share/ca-certificates", "/usr/sbin/update-ca-certificates", &["--fresh"]),
    ("/etc/ca-certificates/trust-source/anchors", "/usr/bin/update-ca-trust", &[]),
    ("/etc/pki/ca-trust/source/anchors", "/usr/bin/update-ca-trust", &[]),
    ("/etc/pki/trust/anchors", "/usr/sbin/update-ca-certificates", &[]),
];

fn anchor(s: &dyn System) -> (&'static str, &'static str, &'static [&'static str]) {
    ANCHORS.into_iter().find(|a| s.exists(a.0)).unwrap_or(ANCHORS[0])
}

/// The copy of the certificate on Linux.
pub fn anchor_file(s: &dyn System, ca: &Installed) -> String {
    format!("{}/rorchestrator-mitm-{}.crt", anchor(s).0, ca.id)
}

/// The database Electron programs of this user read on Linux.
fn nss(s: &dyn System) -> Option<String> {
    let db = format!("{}/.pki/nssdb", std::env::var("HOME").ok()?);
    (s.exists(&db) && s.exists(NSS_TOOL)).then(|| format!("sql:{db}"))
}
const NSS_TOOL: &str = "/usr/bin/certutil";

/// Makes programs of this computer accept the certificate authority.
pub fn trust(s: &dyn System, ca: &Installed) -> Vec<Cmd> {
    let file = ca.file.to_string_lossy();
    match s.os() {
        Os::Windows => vec![Cmd::new(system32("certutil"), &["-addstore", "Root", &file]).root()],
        Os::Mac => {
            let args = ["add-trusted-cert", "-d", "-r", "trustRoot", "-p", "ssl", "-k", KEYCHAIN, &file];
            vec![Cmd::new("/usr/bin/security", &args).root()]
        }
        Os::Linux => {
            let (_, update, _) = anchor(s);
            let mut all = vec![
                Cmd::new("/bin/cp", &[&file, &anchor_file(s, ca)]).root(),
                Cmd::new(update, &[]).root(),
            ];
            all.extend(nss(s).map(|db| {
                Cmd::new(NSS_TOOL, &["-d", &db, "-A", "-t", "C,,", "-n", &ca.name(), "-i", &file]).optional()
            }));
            all
        }
    }
}

/// The reverse of [`trust`], by fingerprint: no other certificate can match.
pub fn untrust(s: &dyn System, ca: &Installed) -> Vec<Cmd> {
    let file = ca.file.to_string_lossy();
    match s.os() {
        Os::Windows => vec![Cmd::new(system32("certutil"), &["-delstore", "Root", &ca.sha1]).root()],
        Os::Mac => vec![
            Cmd::new("/usr/bin/security", &["remove-trusted-cert", "-d", &file]).root().optional(),
            Cmd::new("/usr/bin/security", &["delete-certificate", "-Z", &ca.sha1, KEYCHAIN]).root(),
        ],
        Os::Linux => {
            let (_, update, fresh) = anchor(s);
            let mut all = vec![Cmd::new("/bin/rm", &["-f", &anchor_file(s, ca)]).root(), Cmd::new(update, fresh).root()];
            all.extend(nss(s).map(|db| Cmd::new(NSS_TOOL, &["-d", &db, "-D", "-n", &ca.name()]).optional()));
            all
        }
    }
}

/// Whether the system accepts exactly this certificate.
pub fn is_trusted(s: &dyn System, ca: &Installed) -> bool {
    let file = ca.file.to_string_lossy();
    match s.os() {
        Os::Windows => s.run(&Cmd::new(system32("certutil"), &["-store", "Root", &ca.sha1]), None).is_ok(),
        Os::Mac => {
            let find = Cmd::new("/usr/bin/security", &["find-certificate", "-a", "-Z", "-c", &ca.name(), KEYCHAIN]);
            let verify = Cmd::new("/usr/bin/security", &["verify-cert", "-c", &file, "-p", "ssl", "-k", KEYCHAIN]);
            s.run(&find, None).is_ok_and(|out| out.to_uppercase().contains(&ca.sha1)) && s.run(&verify, None).is_ok()
        }
        Os::Linux => {
            let copy = s.read(Path::new(&anchor_file(s, ca)));
            copy.is_ok_and(|copy| s.read(&ca.file).is_ok_and(|ours| ours == copy))
        }
    }
}

pub fn flush_dns(os: Os) -> Vec<Cmd> {
    match os {
        Os::Windows => vec![Cmd::new(system32("ipconfig"), &["/flushdns"]).optional()],
        Os::Mac => vec![
            Cmd::new("/usr/bin/dscacheutil", &["-flushcache"]).root().optional(),
            Cmd::new("/usr/bin/killall", &["-HUP", "mDNSResponder"]).root().optional(),
        ],
        Os::Linux => vec![Cmd::new("/usr/bin/resolvectl", &["flush-caches"]).root().optional()],
    }
}

/// Puts a prepared file in the place of the hosts file, keeping its owner and rights.
pub fn copy_hosts(from: &Path, to: &Path) -> Cmd {
    Cmd::new("/bin/cp", &[&from.to_string_lossy(), &to.to_string_lossy()]).root()
}

/// The certificate file Node programs of this user add to theirs.
pub fn node_ca(s: &dyn System) -> Option<String> {
    let value = match s.os() {
        Os::Windows => {
            let out = s.run(&Cmd::new(system32("reg"), &["query", r"HKCU\Environment", "/v", NODE_CA]), None).ok()?;
            let line = out.lines().find(|l| l.trim_start().starts_with(NODE_CA))?;
            line.split_once("_SZ")?.1.trim().to_string()
        }
        Os::Mac => s.run(&Cmd::new("/bin/launchctl", &["getenv", NODE_CA]), None).ok()?.trim().to_string(),
        Os::Linux => return None,
    };
    (!value.is_empty()).then_some(value)
}

pub fn set_node_ca(os: Os, file: &str) -> Option<Cmd> {
    match os {
        Os::Windows => Some(Cmd::new(system32("setx"), &[NODE_CA, file]).optional()),
        Os::Mac => Some(Cmd::new("/bin/launchctl", &["setenv", NODE_CA, file]).optional()),
        Os::Linux => None,
    }
}

pub fn unset_node_ca(os: Os) -> Option<Cmd> {
    match os {
        Os::Windows => {
            let script = format!("[Environment]::SetEnvironmentVariable('{NODE_CA}', $null, 'User')");
            Some(powershell(&script).optional())
        }
        Os::Mac => Some(Cmd::new("/bin/launchctl", &["unsetenv", NODE_CA]).optional()),
        Os::Linux => None,
    }
}

/// Does nothing: shows whether sudo takes the password.
pub fn check_password() -> Cmd {
    Cmd::new("/usr/bin/true", &[]).root()
}

/// Who listens on port 443.
pub fn port_owner(s: &dyn System) -> Option<Owner> {
    if s.os() == Os::Windows {
        let script = "$c = Get-NetTCPConnection -LocalPort 443 -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalAddress -in '127.0.0.1', '0.0.0.0', '::' } | Select-Object -First 1; if ($c) { \"$($c.OwningProcess) $((Get-Process -Id $c.OwningProcess -ErrorAction SilentlyContinue).ProcessName)\" }";
        return parse_owner(&s.run(&powershell(script), None).ok()?);
    }
    let lsof = ["/usr/sbin/lsof", "/usr/bin/lsof", "/sbin/lsof"].into_iter().find(|p| s.exists(p))?;
    let cmd = Cmd::new(lsof, &["-nP", "-iTCP:443", "-sTCP:LISTEN", "-t"]).root();
    let pid = s.run(&cmd, None).ok()?.lines().next()?.trim().parse::<u32>().ok()?;
    let name = s.run(&Cmd::new("/bin/ps", &["-p", &pid.to_string(), "-o", "comm="]), None).unwrap_or_default();
    parse_owner(&format!("{pid} {}", name.trim().rsplit('/').next().unwrap_or_default()))
}

fn parse_owner(text: &str) -> Option<Owner> {
    let (pid, name) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
    let name = if name.trim().is_empty() { "unknown" } else { name.trim() };
    Some(Owner { pid: pid.parse().ok()?, name: name.into() })
}

pub fn end_process(os: Os, pid: u32) -> Cmd {
    match os {
        Os::Windows => Cmd::new(system32("taskkill"), &["/F", "/PID", &pid.to_string()]).root(),
        _ => Cmd::new("/bin/kill", &["-9", &pid.to_string()]).root(),
    }
}

/// This computer.
pub struct Real;

impl Real {
    fn spawn(program: &str, args: &[String]) -> std::process::Command {
        let mut c = std::process::Command::new(program);
        c.args(args).env("LC_ALL", "C").current_dir(std::env::temp_dir());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        c
    }
}

impl System for Real {
    fn os(&self) -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }

    fn privilege(&self) -> Privilege {
        // The integrity level of an administrator or the system. Unlike `net session`
        // of the JS this needs no service.
        #[cfg(windows)]
        let own = self
            .run(&Cmd::new(system32("whoami"), &["/groups", "/fo", "csv", "/nh"]), None)
            .is_ok_and(|groups| ["\"S-1-16-12288\"", "\"S-1-16-16384\""].iter().any(|level| groups.contains(level)));
        #[cfg(unix)]
        let own = rustix::process::geteuid().is_root();
        if own {
            return Privilege::Own;
        }
        if cfg!(windows) || !self.exists(SUDO) {
            return Privilege::Missing;
        }
        match self.run(&Cmd::new(SUDO, &["-k", "-n", "/usr/bin/true"]), None) {
            Ok(_) => Privilege::Sudo,
            Err(_) => Privilege::SudoPassword,
        }
    }

    fn hosts_file(&self) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(system32("x")).with_file_name(r"drivers\etc\hosts")
        } else {
            "/etc/hosts".into()
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn write(&self, path: &Path, content: &[u8]) -> io::Result<()> {
        std::fs::write(path, content)
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn run(&self, cmd: &Cmd, password: Option<&str>) -> Result<String, String> {
        use std::process::Stdio;
        #[cfg(unix)]
        let sudo = !rustix::process::geteuid().is_root() && self.exists(SUDO);
        #[cfg(not(unix))]
        let sudo = false;
        let (program, args) = cmd.argv(sudo);
        let mut c = Self::spawn(&program, &args);
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Cannot run {program}: {e}"))?;
        // Only sudo gets to see it.
        if let Some(mut stdin) = child.stdin.take()
            && sudo
            && cmd.root
        {
            send_password(&mut stdin, password);
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        Err(explain(&out.stderr, &out.stdout, out.status.code()))
    }

    fn runs(&self, pid: u32, name: &str) -> bool {
        i32::try_from(pid).is_ok_and(|pid| crate::api::system::process::runs(pid, name))
    }

    fn private_dir(&self, path: &Path) -> Result<(), String> {
        let text = |e: io::Error| format!("Cannot protect {}: {e}", path.display());
        std::fs::create_dir_all(path).map_err(text)?;
        #[cfg(unix)]
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700)).map_err(text)?;
        #[cfg(windows)]
        {
            let me = self.run(&Cmd::new(system32("whoami"), &["/user", "/fo", "csv", "/nh"]), None)?;
            let sid = me.trim().rsplit(',').next().unwrap_or_default().trim_matches('"').to_string();
            if !sid.starts_with("S-1-") {
                return Err(format!("Cannot protect {}: unknown user", path.display()));
            }
            let grant = format!("*{sid}:(OI)(CI)F");
            let args = [&*path.to_string_lossy(), "/inheritance:r", "/grant:r", &grant];
            self.run(&Cmd::new(system32("icacls"), &args), None)?;
        }
        Ok(())
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    fn listen(&self, password: Option<&str>, id: &str) -> Result<Port, String> {
        match TcpListener::bind(("127.0.0.1", 443)) {
            Ok(listener) => Ok(Port { listener, helper: None }),
            #[cfg(unix)]
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => super::helper::start(password, id),
            Err(e) => Err(format!("Cannot listen on 127.0.0.1:443: {e}")),
        }
    }
}

pub(super) fn send_password(stdin: &mut impl io::Write, password: Option<&str>) {
    let line = zeroize::Zeroizing::new(format!("{}\n", password.unwrap_or_default()));
    let _ = stdin.write_all(line.as_bytes());
    let _ = stdin.flush();
}

/// The error text of a failed command.
pub(super) fn explain(stderr: &[u8], stdout: &[u8], code: Option<i32>) -> String {
    let (err, out) = (String::from_utf8_lossy(stderr), String::from_utf8_lossy(stdout));
    let said = if err.trim().is_empty() { out.trim() } else { err.trim() };
    if ["incorrect password", "Sorry, try again", "no password was provided"].iter().any(|m| said.contains(m)) {
        return "Wrong sudo password".into();
    }
    if said.is_empty() {
        return format!("Exit code {}", code.map_or("unknown".into(), |c| c.to_string()));
    }
    said.chars().take(500).collect()
}

