//! The certificate authority of this installation (`src/mitm/cert/rootCA.js`).
//! Its key never leaves a directory only the user can open, and it can sign for
//! nothing but the hosts in `tools.rs`.

use super::system::System;
use super::tools::all_hosts;
use jsval::{Js, Value, json};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, CidrSubnet, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, KeyPair, KeyUsagePurpose, NameConstraints,
};
use sha1::{Digest, Sha1};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{ServerConfig, crypto::ring, version};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const VALID: u32 = 730;
/// Renewed at the first start this close to its end.
const RENEW: u32 = 30;

/// What is known about the authority without its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    /// Eight hex digits; also marks the lines in the hosts file.
    pub id: String,
    /// `rootCA.crt`
    pub file: PathBuf,
    /// Upper case SHA-1 of the certificate.
    pub sha1: String,
    created: u64,
    hosts: Vec<String>,
}

pub struct Ca {
    pub info: Installed,
    certificate: Certificate,
    key: KeyPair,
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Installed {
    pub fn name(&self) -> String {
        format!("ROrchestrator MITM CA {}", self.id)
    }

    /// The authority in `dir`, whether it is still good or not.
    pub fn read(dir: &Path) -> Option<Self> {
        let saved = jsval::parse(&std::fs::read_to_string(dir.join("ca.json")).ok()?)?;
        let id = saved.at("id").text();
        let sha1 = saved.at("sha1").text();
        let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
        (hex(id, 8) && hex(sha1, 40)).then(|| Installed {
            id: id.into(),
            file: dir.join("rootCA.crt"),
            sha1: sha1.into(),
            created: saved.at("created").as_u64().unwrap_or(0),
            hosts: saved.at("hosts").items().iter().map(|h| h.text().to_string()).collect(),
        })
    }

    /// Stands for an authority that does not exist yet.
    pub fn planned(dir: &Path) -> Self {
        Installed {
            id: "(new)".into(),
            file: dir.join("rootCA.crt"),
            sha1: "(fingerprint)".into(),
            created: 0,
            hosts: Vec::new(),
        }
    }

    fn params(&self) -> CertificateParams {
        let mut p = CertificateParams::default();
        p.distinguished_name = DistinguishedName::new();
        p.distinguished_name.push(DnType::CommonName, self.name());
        p.distinguished_name.push(DnType::OrganizationName, "ROrchestrator");
        let created = UNIX_EPOCH + Duration::from_secs(self.created);
        // Clocks of the clients are this one; a little slack for changes of it.
        p.not_before = (created - DAY).into();
        p.not_after = (created + DAY * VALID).into();
        p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.name_constraints = Some(NameConstraints {
            permitted_subtrees: self.hosts.iter().map(|h| GeneralSubtree::DnsName(h.clone())).collect(),
            // Leaving addresses out would allow all of them.
            excluded_subtrees: vec![
                GeneralSubtree::IpAddress(CidrSubnet::V4([0; 4], [0; 4])),
                GeneralSubtree::IpAddress(CidrSubnet::V6([0; 16], [0; 16])),
            ],
        });
        p
    }

    fn is_current(&self, now: SystemTime) -> bool {
        self.hosts.iter().map(String::as_str).eq(all_hosts())
            && secs(now + DAY * RENEW) < self.created + (DAY * VALID).as_secs()
            && self.created <= secs(now + DAY)
    }
}

impl Ca {
    /// The authority in `dir`; `None` when a new one is needed.
    pub fn load(dir: &Path) -> Option<Self> {
        let info = Installed::read(dir).filter(|i| i.is_current(SystemTime::now()))?;
        let pem = std::fs::read_to_string(&info.file).ok()?;
        if fingerprint(&pem)? != info.sha1 {
            return None;
        }
        let key = zeroize::Zeroizing::new(std::fs::read_to_string(dir.join("rootCA.key")).ok()?);
        let key = KeyPair::from_pem(&key).ok()?;
        // Only its name and key matter for signing, and those are the same.
        let certificate = info.params().self_signed(&key).ok()?;
        Some(Ca { info, certificate, key })
    }

    pub fn create(system: &dyn System, dir: &Path) -> Result<Self, String> {
        let text = |e: rcgen::Error| format!("Cannot make the certificate authority: {e}");
        // Before anything is written: the key must never be readable by others.
        system.private_dir(dir)?;
        let mut info = Installed {
            id: hex::encode(jsval::env::random_bytes(4)),
            file: dir.join("rootCA.crt"),
            sha1: String::new(),
            created: secs(SystemTime::now()),
            hosts: all_hosts().map(String::from).collect(),
        };
        let key = KeyPair::generate().map_err(text)?;
        let certificate = info.params().self_signed(&key).map_err(text)?;
        info.sha1 = hex::encode_upper(Sha1::digest(certificate.der()));
        save(&dir.join("rootCA.key"), &zeroize::Zeroizing::new(key.serialize_pem()))?;
        save(&info.file, &certificate.pem())?;
        let about: Value = json!({"id": info.id, "sha1": info.sha1, "created": info.created, "hosts": info.hosts});
        save(&dir.join("ca.json"), &jsval::stringify(&about))?;
        Ok(Ca { info, certificate, key })
    }

    /// TLS for one host, with a new key that stays in memory.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>, String> {
        let text = |e: rcgen::Error| e.to_string();
        let mut p = CertificateParams::new(vec![host.to_string()]).map_err(text)?;
        p.distinguished_name = DistinguishedName::new();
        p.distinguished_name.push(DnType::CommonName, host);
        let now = SystemTime::now();
        p.not_before = (now - DAY).into();
        p.not_after = (now + DAY * RENEW).into();
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.use_authority_key_identifier_extension = true;
        let key = KeyPair::generate().map_err(text)?;
        let leaf = p.signed_by(&key, &self.certificate, &self.key).map_err(text)?;
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        // Only programs on this computer connect here: post-quantum keys would add nothing.
        #[allow(deprecated)]
        let mut config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_protocol_versions(&[&version::TLS13, &version::TLS12])
            .and_then(|b| b.with_no_client_auth().with_single_cert(vec![leaf.der().clone()], key))
            .map_err(|e| e.to_string())?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

pub fn forget(dir: &Path) {
    for file in ["rootCA.key", "rootCA.crt", "ca.json"] {
        let _ = std::fs::remove_file(dir.join(file));
    }
}

fn fingerprint(pem: &str) -> Option<String> {
    use base64::Engine;
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).map(str::trim).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
    Some(hex::encode_upper(Sha1::digest(der)))
}

/// A file of ours, readable by the user only.
pub fn save(path: &Path, content: impl AsRef<[u8]>) -> Result<(), String> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
        .and_then(|mut f| f.write_all(content.as_ref()))
        .map_err(|e| format!("Cannot write {}: {e}", path.display()))
}
