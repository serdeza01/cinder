//! Shared proxy state.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio_rustls::TlsConnector;
use tracing::{info, warn};

use crate::ca::Ca;
use crate::cdn_cache::AttachmentCache;
use crate::config::{Config, Paths};
use crate::store::Store;

#[derive(Debug, Default, Clone)]
pub struct GroupDm {
    pub name: Option<String>,
    pub recipients: HashSet<u64>,
    /// Full channel object as sent by Discord (for the temporary rename).
    pub raw: Option<Value>,
}

/// What we know about the current Discord session (READY and later events).
#[derive(Debug, Default)]
pub struct Session {
    pub self_id: Option<u64>,
    /// Your own user object (READY).
    pub self_user: Option<Value>,
    /// Every private channel (DMs and group DMs).
    pub private_channels: HashSet<u64>,
    pub group_dms: HashMap<u64, GroupDm>,
    /// Private channels that are only message requests (or spam).
    pub dm_requests: HashSet<u64>,
    /// Display names of known users.
    pub users: HashMap<u64, String>,
    /// Last known presence of each user, as sent by Discord.
    pub presences: HashMap<u64, Value>,
    /// Last full user objects received (original names, no icons).
    pub users_full: HashMap<u64, Value>,
    /// Who is typing where: private channel → (user → expected end).
    pub typing: HashMap<u64, HashMap<u64, Instant>>,
    /// The other person of each 1:1 DM (channel → user).
    pub dm_recipients: HashMap<u64, u64>,
    /// Servers: what each one has, for the mods that need it.
    pub guilds: crate::plugins::guilds::Guilds,
    /// What you are doing (games, Spotify…), from SESSIONS_REPLACE.
    pub own_activities: Vec<Value>,
    /// Friends, blocked people, voice channels, sessions (received mods).
    pub received: crate::plugins::received::State,
    /// Your presence as Phoenix sends it, and what the status mods add.
    pub status: crate::plugins::status::State,
    /// Unread channels, roles, your voice channel (action mods).
    pub actions: crate::plugins::actions::State,
    /// Watched people's statuses (online alerts).
    pub online: crate::plugins::online::State,
}

/// Event to send to Phoenix on the gateway (type, data).
pub type Injected = (String, Value);

pub struct App {
    cfg: RwLock<Arc<Config>>,
    pub paths: Paths,
    pub verbose: bool,
    pub ca: Ca,
    pub store: Store,
    pub attachments: AttachmentCache,
    /// HTTPS client to the real Discord servers.
    pub http: reqwest::Client,
    /// TLS to the real Discord servers for the gateway WebSocket.
    pub upstream_tls: TlsConnector,
    pub session: Mutex<Session>,
    /// Switches the gateway to passthrough after a decoding error, so that
    /// Phoenix can always reconnect.
    pub gateway_passthrough: AtomicBool,
    /// Private channel list loaded through the API for the current session.
    pub channels_loaded: AtomicBool,
    pub channels_fetching: AtomicBool,
    /// Channel to the active gateway connection, to send our own events.
    pub injector: Mutex<Option<UnboundedSender<Injected>>>,
    /// Secret for the local control commands (written to `control.token`).
    pub control_token: String,
    /// Bumped at each change of settings, so that the tray menu can follow.
    pub cfg_version: AtomicU64,
    /// New versions of cinder.
    pub updates: crate::update::Updater,
    /// Notifications waiting for the tray icon to show them.
    notices: Mutex<Vec<(String, String)>>,
    /// Set to make cinder quit: the tray loop looks at it every second.
    pub quit: AtomicBool,
    /// Phoenix's headers, for the API calls of the mods.
    pub api_auth: crate::discord_api::Auth,
    /// Channel to send our own payloads to Discord on the gateway.
    pub upstream: Mutex<Option<UnboundedSender<Value>>>,
    /// Mods paused: traffic is relayed unchanged.
    pub safe: crate::safe_mode::SafeMode,
    /// Reminders set with "Remind me".
    pub reminders: crate::plugins::reminders::Reminders,
    /// Your groups of private chats.
    pub dm_groups: crate::plugins::dm_groups::DmGroups,
    /// When each mod last did something, and the errors caught.
    pub health: crate::health::Health,
}

fn random_token() -> String {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    let mut h = sha1_smol::Sha1::new();
    h.update(&nanos.to_le_bytes());
    h.update(&std::process::id().to_le_bytes());
    h.update(format!("{:p}", &nanos).as_bytes());
    h.digest().to_string()
}

impl App {
    pub fn new(
        cfg: Config,
        paths: Paths,
        verbose: bool,
        ca: Ca,
        store: Store,
        attachments: AttachmentCache,
        control_token: Option<String>,
    ) -> Result<Arc<Self>> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .use_rustls_tls()
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(15))
            .build()?;

        let paths_root = paths.root.clone();
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Arc::new(Self {
            cfg: RwLock::new(Arc::new(cfg)),
            paths,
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
            // Kept across a restart (update), so that an open settings page keeps working.
            control_token: control_token
                .filter(|t| t.len() == 40 && t.chars().all(|c| c.is_ascii_hexdigit()))
                .unwrap_or_else(random_token),
            cfg_version: AtomicU64::new(0),
            updates: crate::update::Updater::new(),
            notices: Mutex::new(Vec::new()),
            quit: AtomicBool::new(false),
            api_auth: Default::default(),
            upstream: Mutex::new(None),
            safe: crate::safe_mode::SafeMode::load(&paths_root),
            reminders: crate::plugins::reminders::Reminders::load(&paths_root),
            dm_groups: crate::plugins::dm_groups::DmGroups::load(&paths_root),
            health: crate::health::Health::load(&paths_root),
        }))
    }

    /// Current configuration (a cheap snapshot).
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    /// Changes the configuration and saves it.
    pub fn update_cfg(&self, change: impl FnOnce(&mut Config)) {
        let new = {
            let mut guard = self.cfg.write().unwrap();
            let mut cfg = (**guard).clone();
            change(&mut cfg);
            let new = Arc::new(cfg);
            *guard = new.clone();
            new
        };
        self.cfg_version.fetch_add(1, Ordering::Relaxed);
        if let Err(e) = new.save(&self.paths.config) {
            warn!("cannot save the config: {e:#}");
        }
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
        let paths = Paths {
            root: dir.clone(),
            config: dir.join("config.toml"),
            ca_dir: dir.join("ca"),
            db: dir.join("messages.sqlite"),
            attachments: dir.join("attachments"),
            install_state: dir.join("install.json"),
        };
        std::fs::create_dir_all(&paths.ca_dir).unwrap();
        let ca = Ca::load_or_create(&paths).unwrap();
        let store = Store::open_in_memory().unwrap();
        let attachments = AttachmentCache::new(paths.attachments.clone(), Default::default());
        Self::new(Config::default(), paths, false, ca, store, attachments, None).unwrap()
    }

    /// Shows a system notification (from the tray icon).
    pub fn notify(&self, title: &str, text: &str) {
        info!("notification: {title}");
        self.notices.lock().unwrap().push((title.to_string(), text.to_string()));
    }

    /// Notifications to show now.
    pub fn take_notices(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }

    /// Makes cinder quit cleanly (the tray icon goes away), or anyway after a few seconds.
    pub fn request_quit(&self) {
        self.quit.store(true, Ordering::Relaxed);
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(8));
            std::process::exit(0);
        });
    }

    /// Sends an event to Phoenix as if it came from Discord.
    /// Dropped when no gateway connection is ready.
    pub fn inject(&self, t: &str, d: Value) {
        if self.safe.is_active() {
            return;
        }
        if let Some(tx) = self.injector.lock().unwrap().as_ref() {
            let _ = tx.send((t.to_string(), d));
        }
    }

    /// After a crash caught by safe mode: locks the crashed code held work again.
    pub fn clear_poison(&self) {
        self.cfg.clear_poison();
        self.session.clear_poison();
        self.injector.clear_poison();
        self.notices.clear_poison();
        self.upstream.clear_poison();
        self.store.clear_poison();
        self.attachments.clear_poison();
        self.api_auth.clear_poison();
        crate::plugins::clear_poison();
    }

    pub fn self_id(&self) -> Option<u64> {
        self.session.lock().unwrap().self_id
    }

    pub fn is_private_channel(&self, channel_id: u64) -> bool {
        self.session.lock().unwrap().private_channels.contains(&channel_id)
    }

    /// Hosts whose traffic is decrypted and modified. Everything else is tunneled as is.
    pub fn should_intercept(host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        matches!(
            host.as_str(),
            "discord.com" | "ptb.discord.com" | "canary.discord.com" | "cdn.discordapp.com" | "media.discordapp.net"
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

    #[test]
    fn config_changes_are_saved() {
        let app = App::for_tests();
        app.update_cfg(|c| c.silent_typing.enabled = false);
        assert!(!app.cfg().silent_typing.enabled);
        let saved =
            crate::config::Config::load_or_create(&app.paths.config, crate::config::ReleaseChannel::Stable).unwrap();
        assert!(!saved.silent_typing.enabled);
    }
}
