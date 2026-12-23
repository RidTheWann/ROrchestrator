//! A computer that only exists in memory. It records the commands it is given
//! and plays the part of the certificate store, the hosts file and port 443.
//! For tests, and for looking at the page (`RORCHESTRATOR_MITM_FAKE=1`).

use super::ca::Installed;
use super::system::{Cmd, Os, Port, Privilege, System};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub const HOSTS: &[u8] = b"# The user's own\r\n127.0.0.1 localhost\r\n";

pub struct Computer {
    pub os: Os,
    pub privilege: Privilege,
    pub password: &'static str,
    /// Commands as they would be started, one per line.
    pub ran: Vec<String>,
    pub files: HashMap<PathBuf, Vec<u8>>,
    pub places: Vec<&'static str>,
    /// Fingerprint of the trusted certificate.
    pub trusted: Option<String>,
    pub node_ca: Option<String>,
    /// Pid and name of the program on port 443.
    pub port_owner: Option<(u32, &'static str)>,
    /// Where connections to port 443 arrive.
    pub port: u16,
    /// Commands with this text fail.
    pub broken: Option<&'static str>,
}

#[derive(Clone)]
pub struct Fake(pub Arc<Mutex<Computer>>);

impl Default for Fake {
    fn default() -> Self {
        Self::new(Os::Windows, Privilege::Own)
    }
}

impl Fake {
    pub fn new(os: Os, privilege: Privilege) -> Self {
        let fake = Fake(Arc::new(Mutex::new(Computer {
            os,
            privilege,
            password: "hunter2",
            ran: Vec::new(),
            files: HashMap::new(),
            places: vec!["/usr/local/share/ca-certificates", "/usr/bin/lsof"],
            trusted: None,
            node_ca: None,
            port_owner: None,
            port: 0,
            broken: None,
        })));
        let hosts = fake.hosts_file();
        fake.computer().files.insert(hosts, HOSTS.to_vec());
        fake
    }

    pub fn computer(&self) -> MutexGuard<'_, Computer> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl System for Fake {
    fn os(&self) -> Os {
        self.computer().os
    }

    fn privilege(&self) -> Privilege {
        self.computer().privilege
    }

    fn hosts_file(&self) -> PathBuf {
        if self.os() == Os::Windows { r"C:\Windows\System32\drivers\etc\hosts" } else { "/etc/hosts" }.into()
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let known = self.computer().files.get(path).cloned();
        known.map_or_else(|| std::fs::read(path), Ok)
    }

    fn write(&self, path: &Path, content: &[u8]) -> io::Result<()> {
        let mut c = self.computer();
        c.ran.push(format!("write {}", path.display()));
        if c.broken == Some("write") {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        c.files.insert(path.into(), content.to_vec());
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        self.computer().places.contains(&path)
    }

    fn run(&self, cmd: &Cmd, password: Option<&str>) -> Result<String, String> {
        let mut c = self.computer();
        let (program, args) = cmd.argv(matches!(c.privilege, Privilege::Sudo | Privilege::SudoPassword));
        let line = format!("{program} {}", args.join(" "));
        tracing::info!("[MITM] not run: {line}");
        c.ran.push(line.clone());
        if cmd.root && c.privilege == Privilege::SudoPassword && password != Some(c.password) {
            return Err("Wrong sudo password".into());
        }
        if c.broken.is_some_and(|b| line.contains(b)) {
            return Err("it does not work".into());
        }
        let args: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
        let last = args.last().copied().unwrap_or_default();
        let done = Ok(String::new());
        match args.as_slice() {
            ["-addstore", ..] | ["add-trusted-cert", ..] => {
                let dir = Path::new(last).parent().unwrap_or(Path::new(""));
                c.trusted = Installed::read(dir).map(|i| i.sha1);
                done
            }
            ["-delstore", ..] | ["delete-certificate", ..] => {
                c.trusted = c.trusted.take().filter(|t| !args.contains(&t.as_str()));
                done
            }
            ["-store", ..] if c.trusted.as_deref() != Some(last) => Err("Not found".into()),
            ["find-certificate", ..] => Ok(format!("SHA-1 hash: {}", c.trusted.as_deref().unwrap_or_default())),
            ["-f", file] => {
                c.files.remove(Path::new(file));
                done
            }
            [from, to] if cmd.program.ends_with("/cp") => {
                let known = c.files.get(Path::new(from)).cloned();
                let content = known.map_or_else(|| std::fs::read(from), Ok).map_err(|e| e.to_string())?;
                c.files.insert(to.into(), content);
                done
            }
            ["query", ..] | ["getenv", ..] => match &c.node_ca {
                Some(file) if args[0] == "query" => Ok(format!("\r\n    NODE_EXTRA_CA_CERTS    REG_SZ    {file}\r\n")),
                Some(file) => Ok(format!("{file}\n")),
                None => Err("Not set".into()),
            },
            ["NODE_EXTRA_CA_CERTS", file] | ["setenv", _, file] => {
                c.node_ca = Some((*file).into());
                done
            }
            ["unsetenv", ..] => {
                c.node_ca = None;
                done
            }
            [.., script] if script.contains("SetEnvironmentVariable") => {
                c.node_ca = None;
                done
            }
            [.., script] if script.contains("Get-NetTCPConnection") => {
                Ok(c.port_owner.map(|(pid, name)| format!("{pid} {name}\r\n")).unwrap_or_default())
            }
            ["-nP", ..] => c.port_owner.map(|(pid, _)| format!("{pid}\n")).ok_or("None".into()),
            ["-p", _, "-o", "comm="] => Ok(c.port_owner.map(|(_, name)| format!("/usr/sbin/{name}\n")).unwrap_or_default()),
            ["/F", ..] | ["-9", ..] => {
                c.port_owner = None;
                done
            }
            _ => done,
        }
    }

    fn runs(&self, pid: u32, _: &str) -> bool {
        pid == 4242
    }

    fn private_dir(&self, path: &Path) -> Result<(), String> {
        self.computer().ran.push("protect the directory".into());
        std::fs::create_dir_all(path).map_err(|e| e.to_string())
    }

    fn listen(&self, password: Option<&str>, _: &str) -> Result<Port, String> {
        let mut c = self.computer();
        c.ran.push("listen".into());
        if c.broken == Some("listen") || (c.privilege == Privilege::SudoPassword && password != Some(c.password)) {
            return Err("Cannot listen on 127.0.0.1:443: denied".into());
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        c.port = listener.local_addr().map_err(|e| e.to_string())?.port();
        Ok(Port { listener, helper: None })
    }
}
