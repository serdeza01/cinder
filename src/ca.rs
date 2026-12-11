//! Local certificate authority.
//!
//! The CA carries a name constraint (RFC 5280): it can ONLY sign certificates
//! for Discord domains. Even if its private key leaked, it could not be used
//! to intercept any other website. Every install generates its own CA.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, NameConstraints, SerialNumber,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tracing::info;

use crate::config::Paths;

pub const CA_COMMON_NAME: &str = "Cinder Local CA (Discord domains only)";

/// The only domains (and subdomains) the CA is allowed to sign.
pub const PERMITTED_DOMAINS: &[&str] = &["discord.com", "discord.gg", "discordapp.com", "discordapp.net"];

pub struct Ca {
    /// CA name and key, used to sign the certificates of Discord domains.
    issuer: Issuer<'static, KeyPair>,
    der: Vec<u8>,
    configs: Mutex<HashMap<String, Arc<rustls::ServerConfig>>>,
}

fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, CA_COMMON_NAME);
    dn.push(DnType::OrganizationName, "Cinder");
    params.distinguished_name = dn;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: PERMITTED_DOMAINS.iter().map(|d| GeneralSubtree::DnsName((*d).to_string())).collect(),
        excluded_subtrees: Vec::new(),
    });
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2036, 1, 1);
    params
}

fn random_serial(seed: &str) -> SerialNumber {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    let mut hasher = sha1_smol::Sha1::new();
    hasher.update(seed.as_bytes());
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    let mut bytes = hasher.digest().bytes()[..16].to_vec();
    bytes[0] &= 0x7f;
    SerialNumber::from(bytes)
}

impl Ca {
    fn cert_pem_path(paths: &Paths) -> PathBuf {
        paths.ca_dir.join("cinder-ca.pem")
    }

    fn key_path(paths: &Paths) -> PathBuf {
        paths.ca_dir.join("cinder-ca.key")
    }

    pub fn cer_path(paths: &Paths) -> PathBuf {
        paths.ca_dir.join("cinder-ca.cer")
    }

    /// Loads the existing CA, or creates a new one on first run.
    pub fn load_or_create(paths: &Paths) -> Result<Self> {
        let cert_path = Self::cert_pem_path(paths);
        let key_path = Self::key_path(paths);
        let cer_path = Self::cer_path(paths);

        if cert_path.exists() && key_path.exists() && cer_path.exists() {
            let key_pem = std::fs::read_to_string(&key_path).context("reading the CA key")?;
            let key = KeyPair::from_pem(&key_pem).context("invalid CA key")?;
            // Same name and same key as the installed CA: certificates signed
            // by this issuer are valid for the CA on disk.
            let der = std::fs::read(&cer_path).context("reading the CA certificate")?;
            return Ok(Self::new(Issuer::new(ca_params(), key), der));
        }

        info!("creating a new local certificate authority");
        let key = KeyPair::generate()?;
        let mut params = ca_params();
        params.serial_number = Some(random_serial("cinder-ca"));
        let cert = params.self_signed(&key)?;
        std::fs::write(&cert_path, cert.pem())?;
        std::fs::write(&key_path, key.serialize_pem())?;
        std::fs::write(&cer_path, cert.der().as_ref())?;
        let der = cert.der().to_vec();
        Ok(Self::new(Issuer::new(params, key), der))
    }

    fn new(issuer: Issuer<'static, KeyPair>, der: Vec<u8>) -> Self {
        Self { issuer, der, configs: Mutex::new(HashMap::new()) }
    }

    /// SHA-1 thumbprint (as used by the Windows certificate store).
    pub fn thumbprint(&self) -> String {
        sha1_smol::Sha1::from(&self.der).digest().to_string().to_uppercase()
    }

    /// TLS server config for `host`, with a certificate signed on the fly.
    pub fn server_config(&self, host: &str) -> Result<Arc<rustls::ServerConfig>> {
        if let Some(cfg) = self.configs.lock().unwrap().get(host) {
            return Ok(cfg.clone());
        }
        let (chain, key) = self.issue(host)?;
        let mut cfg = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(chain, key)?;
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let cfg = Arc::new(cfg);
        self.configs.lock().unwrap().insert(host.to_string(), cfg.clone());
        Ok(cfg)
    }

    fn issue(&self, host: &str) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
        let mut params = CertificateParams::new(vec![host.to_string()])?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host);
        params.distinguished_name = dn;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        params.serial_number = Some(random_serial(host));
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::days(2);
        params.not_after = now + time::Duration::days(300);

        let leaf_key = KeyPair::generate()?;
        let cert = params.signed_by(&leaf_key, &self.issuer)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
        Ok((vec![cert.der().clone()], key))
    }
}

#[cfg(windows)]
mod system {
    use std::path::Path;

    use anyhow::{bail, Result};
    use tracing::info;

    use super::Ca;
    use crate::config::Paths;
    use crate::util::hidden_command;

    fn powershell(script: &str) -> Result<std::process::Output> {
        Ok(hidden_command("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script]).output()?)
    }

    /// True if the CA is in the current user's "Trusted Root Certification Authorities" store.
    pub fn is_installed(ca: &Ca) -> Result<bool> {
        let out = powershell(&format!("Test-Path 'Cert:\\CurrentUser\\Root\\{}'", ca.thumbprint()))?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().eq_ignore_ascii_case("true"))
    }

    /// Installs the CA for the current user (Windows asks for confirmation).
    pub fn install(paths: &Paths, ca: &Ca) -> Result<()> {
        if is_installed(ca)? {
            return Ok(());
        }
        run_certutil(&["-user", "-addstore", "Root"], &Ca::cer_path(paths))?;
        if !is_installed(ca)? {
            bail!("the certificate was not installed (installation declined?)");
        }
        info!("local certificate installed");
        Ok(())
    }

    pub fn uninstall(ca: &Ca) -> Result<()> {
        if !is_installed(ca)? {
            return Ok(());
        }
        let status = hidden_command("certutil").args(["-user", "-delstore", "Root", &ca.thumbprint()]).status()?;
        if !status.success() || is_installed(ca)? {
            bail!("could not remove the certificate");
        }
        info!("local certificate removed");
        Ok(())
    }

    fn run_certutil(args: &[&str], file: &Path) -> Result<()> {
        let status = hidden_command("certutil").args(args).arg(file).status()?;
        if !status.success() {
            bail!("certutil failed ({status})");
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::path::PathBuf;
    use std::process::Command;

    use anyhow::{bail, Context, Result};
    use tracing::info;

    use super::{Ca, CA_COMMON_NAME};
    use crate::config::Paths;

    fn login_keychain() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join("Library/Keychains/login.keychain-db"))
    }

    /// True if the CA is in the login keychain.
    pub fn is_installed(ca: &Ca) -> Result<bool> {
        let out = Command::new("security")
            .args(["find-certificate", "-a", "-Z", "-c", CA_COMMON_NAME])
            .arg(login_keychain()?)
            .output()?;
        Ok(String::from_utf8_lossy(&out.stdout).to_uppercase().contains(&ca.thumbprint()))
    }

    /// Adds the CA to the login keychain as trusted for SSL (macOS asks for
    /// the user's password).
    pub fn install(paths: &Paths, ca: &Ca) -> Result<()> {
        if is_installed(ca)? {
            return Ok(());
        }
        let status = Command::new("security")
            .args(["add-trusted-cert", "-r", "trustRoot", "-p", "ssl", "-k"])
            .arg(login_keychain()?)
            .arg(Ca::cer_path(paths))
            .status()?;
        if !status.success() || !is_installed(ca)? {
            bail!("the certificate was not installed (installation declined?)");
        }
        info!("local certificate installed");
        Ok(())
    }

    pub fn uninstall(ca: &Ca) -> Result<()> {
        if !is_installed(ca)? {
            return Ok(());
        }
        let status = Command::new("security")
            .args(["delete-certificate", "-t", "-Z", &ca.thumbprint()])
            .arg(login_keychain()?)
            .status()?;
        if !status.success() {
            bail!("could not remove the certificate");
        }
        info!("local certificate removed");
        Ok(())
    }
}

pub use system::{install, is_installed, uninstall};
