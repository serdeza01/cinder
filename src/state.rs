//! État partagé du proxy.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio_rustls::TlsConnector;

use crate::ca::Ca;
use crate::cdn_cache::AttachmentCache;
use crate::config::Config;
use crate::store::Store;

#[derive(Debug, Default, Clone)]
pub struct GroupDm {
    pub name: Option<String>,
    pub recipients: HashSet<u64>,
    /// Objet salon complet tel que Discord l'a envoyé (pour le renommage temporaire).
    pub raw: Option<Value>,
}

/// Ce qu'on sait de la session Discord en cours (rempli par READY et les événements).
#[derive(Debug, Default)]
pub struct Session {
    pub self_id: Option<u64>,
    /// Tous les salons privés (MP et groupes).
    pub private_channels: HashSet<u64>,
    pub group_dms: HashMap<u64, GroupDm>,
    /// Noms affichables des utilisateurs connus.
    pub users: HashMap<u64, String>,
    /// Dernière présence connue de chaque utilisateur, telle que Discord l'a envoyée.
    pub presences: HashMap<u64, Value>,
    /// Derniers objets utilisateur complets reçus (noms d'origine, sans icônes).
    pub users_full: HashMap<u64, Value>,
    /// Ton propre objet utilisateur (READY).
    pub self_user: Option<Value>,
    /// Qui écrit où : salon privé → (utilisateur → fin prévue).
    pub typing: HashMap<u64, HashMap<u64, Instant>>,
}

/// Événement à envoyer à Phoenix sur le gateway (type, données).
pub type Injected = (String, Value);

pub struct App {
    pub cfg: Config,
    pub verbose: bool,
    pub ca: Ca,
    pub store: Store,
    pub attachments: AttachmentCache,
    /// Client HTTPS vers les vrais serveurs Discord.
    pub http: reqwest::Client,
    /// TLS vers les vrais serveurs Discord pour le WebSocket du gateway.
    pub upstream_tls: TlsConnector,
    pub session: Mutex<Session>,
    /// Passe le gateway en mode transparent après une erreur de décodage,
    /// pour que Phoenix puisse toujours se reconnecter.
    pub gateway_passthrough: AtomicBool,
    /// Liste des salons privés chargée via l'API pour la session en cours.
    pub channels_loaded: AtomicBool,
    pub channels_fetching: AtomicBool,
    /// Canal vers la connexion gateway active, pour envoyer nos propres événements.
    pub injector: Mutex<Option<UnboundedSender<Injected>>>,
}

impl App {
    pub fn new(cfg: Config, verbose: bool, ca: Ca, store: Store, attachments: AttachmentCache) -> Result<Arc<Self>> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .use_rustls_tls()
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(15))
            .build()?;

        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Arc::new(Self {
            cfg,
            verbose,
            ca,
            store,
            attachments,
            http,
            upstream_tls: TlsConnector::from(Arc::new(tls)),
            session: Mutex::new(Session::default()),
            gateway_passthrough: AtomicBool::new(false),
            channels_loaded: AtomicBool::new(false),
            channels_fetching: AtomicBool::new(false),
            injector: Mutex::new(None),
        }))
    }

    #[cfg(test)]
    pub fn for_tests() -> Arc<Self> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!(
            "cinder-test-app-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = crate::config::Paths {
            root: dir.clone(),
            config: dir.join("config.toml"),
            ca_dir: dir.join("ca"),
            db: dir.join("messages.sqlite"),
            attachments: dir.join("attachments"),
        };
        std::fs::create_dir_all(&paths.ca_dir).unwrap();
        let ca = Ca::load_or_create(&paths).unwrap();
        let store = Store::open_in_memory().unwrap();
        let attachments = AttachmentCache::new(paths.attachments.clone(), Default::default());
        Self::new(Config::default(), false, ca, store, attachments).unwrap()
    }

    /// Envoie un événement à Phoenix comme s'il venait de Discord.
    /// Sans connexion gateway prête, l'événement est abandonné.
    pub fn inject(&self, t: &str, d: Value) {
        if let Some(tx) = self.injector.lock().unwrap().as_ref() {
            let _ = tx.send((t.to_string(), d));
        }
    }

    pub fn self_id(&self) -> Option<u64> {
        self.session.lock().unwrap().self_id
    }

    pub fn is_private_channel(&self, channel_id: u64) -> bool {
        self.session.lock().unwrap().private_channels.contains(&channel_id)
    }

    /// Hôtes dont le trafic est déchiffré et modifié. Tout le reste passe tel quel.
    pub fn should_intercept(host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        matches!(
            host.as_str(),
            "discord.com"
                | "ptb.discord.com"
                | "canary.discord.com"
                | "cdn.discordapp.com"
                | "media.discordapp.net"
        ) || (host.starts_with("gateway") && host.ends_with(".discord.gg"))
    }
}

#[cfg(test)]
mod tests {
    use super::App;

    #[test]
    fn intercepts_only_discord_hosts() {
        assert!(App::should_intercept("discord.com"));
        assert!(App::should_intercept("gateway.discord.gg"));
        assert!(App::should_intercept("gateway-us-east1-b.discord.gg"));
        assert!(App::should_intercept("cdn.discordapp.com"));
        assert!(!App::should_intercept("remote-auth-gateway.discord.gg"));
        assert!(!App::should_intercept("latency.discord.media"));
        assert!(!App::should_intercept("google.com"));
        assert!(!App::should_intercept("discord.com.evil.net"));
    }
}
