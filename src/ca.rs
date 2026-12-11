//! Autorité de certification locale.
//!
//! La CA porte une contrainte de noms (RFC 5280) : elle ne peut signer QUE des
//! certificats pour les domaines Discord. Même si sa clé privée fuitait, elle ne
//! servirait à intercepter aucun autre site.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, KeyPair, KeyUsagePurpose, NameConstraints,
    SerialNumber,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tracing::info;

use crate::config::Paths;

pub const CA_COMMON_NAME: &str = "Cinder Local CA (domaines Discord uniquement)";

/// Seuls domaines (et sous-domaines) que la CA a le droit de signer.
pub const PERMITTED_DOMAINS: &[&str] = &["discord.com", "discord.gg", "discordapp.com", "discordapp.net"];

pub struct Ca {
    issuer: Certificate,
    key: KeyPair,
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
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: PERMITTED_DOMAINS
            .iter()
            .map(|d| GeneralSubtree::DnsName((*d).to_string()))
            .collect(),
        excluded_subtrees: Vec::new(),
    });
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2036, 1, 1);
    params
}

fn random_serial(seed: &str) -> SerialNumber {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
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

    /// Charge la CA existante, ou en crée une nouvelle au premier lancement.
    pub fn load_or_create(paths: &Paths) -> Result<Self> {
        let cert_path = Self::cert_pem_path(paths);
        let key_path = Self::key_path(paths);
        let cer_path = Self::cer_path(paths);

        if cert_path.exists() && key_path.exists() && cer_path.exists() {
            let key_pem = std::fs::read_to_string(&key_path).context("lecture de la clé CA")?;
            let key = KeyPair::from_pem(&key_pem).context("clé CA invalide")?;
            // Même nom et même clé que la CA installée : les certificats signés
            // avec cet émetteur régénéré sont valides pour la CA sur le disque.
            let issuer = ca_params().self_signed(&key)?;
            let der = std::fs::read(&cer_path).context("lecture du certificat CA")?;
            return Ok(Self::new(issuer, key, der));
        }

        info!("création d'une nouvelle autorité de certification locale");
        let key = KeyPair::generate()?;
        let mut params = ca_params();
        params.serial_number = Some(random_serial("cinder-ca"));
        let cert = params.self_signed(&key)?;
        std::fs::write(&cert_path, cert.pem())?;
        std::fs::write(&key_path, key.serialize_pem())?;
        std::fs::write(&cer_path, cert.der().as_ref())?;
        let der = cert.der().to_vec();
        Ok(Self::new(cert, key, der))
    }

    fn new(issuer: Certificate, key: KeyPair, der: Vec<u8>) -> Self {
        Self { issuer, key, der, configs: Mutex::new(HashMap::new()) }
    }

    /// Empreinte SHA-1 (format du magasin Windows).
    pub fn thumbprint(&self) -> String {
        sha1_smol::Sha1::from(&self.der).digest().to_string().to_uppercase()
    }

    /// Configuration TLS serveur pour `host`, avec un certificat signé à la volée.
    pub fn server_config(&self, host: &str) -> Result<Arc<rustls::ServerConfig>> {
        if let Some(cfg) = self.configs.lock().unwrap().get(host) {
            return Ok(cfg.clone());
        }
        let (chain, key) = self.issue(host)?;
        let mut cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(chain, key)?;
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
        let cert = params.signed_by(&leaf_key, &self.issuer, &self.key)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
        Ok((vec![cert.der().clone()], key))
    }
}

fn powershell(script: &str) -> Result<std::process::Output> {
    Ok(Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()?)
}

/// Vrai si la CA est dans le magasin « Autorités de certification racines de
/// confiance » de l'utilisateur courant.
pub fn is_installed(ca: &Ca) -> Result<bool> {
    let out = powershell(&format!("Test-Path 'Cert:\\CurrentUser\\Root\\{}'", ca.thumbprint()))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().eq_ignore_ascii_case("true"))
}

/// Installe la CA pour l'utilisateur courant (Windows affiche une confirmation).
pub fn install(paths: &Paths, ca: &Ca) -> Result<()> {
    if is_installed(ca)? {
        println!("Le certificat est déjà installé ({}).", ca.thumbprint());
        return Ok(());
    }
    let cer = Ca::cer_path(paths);
    println!("Windows va te demander de confirmer l'installation du certificat « {CA_COMMON_NAME} ».");
    println!("Il est limité aux domaines : {}", PERMITTED_DOMAINS.join(", "));
    run_certutil(&["-user", "-addstore", "Root"], &cer)?;
    if !is_installed(ca)? {
        bail!("le certificat n'a pas été installé (installation refusée ?)");
    }
    println!("Certificat installé.");
    Ok(())
}

pub fn uninstall(ca: &Ca) -> Result<()> {
    if !is_installed(ca)? {
        println!("Le certificat n'est pas installé.");
        return Ok(());
    }
    let status = Command::new("certutil")
        .args(["-user", "-delstore", "Root", &ca.thumbprint()])
        .status()?;
    if !status.success() || is_installed(ca)? {
        bail!("échec de la suppression du certificat");
    }
    println!("Certificat supprimé.");
    Ok(())
}

fn run_certutil(args: &[&str], file: &Path) -> Result<()> {
    let status = Command::new("certutil").args(args).arg(file).status()?;
    if !status.success() {
        bail!("certutil a échoué ({status})");
    }
    Ok(())
}
