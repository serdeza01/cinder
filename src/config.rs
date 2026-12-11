//! Configuration (TOML) et chemins utilisés par cinder.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Emplacements des fichiers de cinder.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub config: PathBuf,
    pub ca_dir: PathBuf,
    pub db: PathBuf,
    pub attachments: PathBuf,
}

impl Paths {
    /// `%APPDATA%\cinder` pour la config, la CA et la base des messages,
    /// `%LOCALAPPDATA%\cinder\attachments` pour le cache des pièces jointes.
    /// La variable `CINDER_HOME` regroupe tout dans un seul dossier (tests).
    pub fn resolve() -> Result<Self> {
        let (root, attachments) = match std::env::var_os("CINDER_HOME") {
            Some(home) => {
                let root = PathBuf::from(home);
                let att = root.join("attachments");
                (root, att)
            }
            None => {
                let appdata = std::env::var_os("APPDATA").context("APPDATA introuvable")?;
                let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA introuvable")?;
                (
                    PathBuf::from(appdata).join("cinder"),
                    PathBuf::from(local).join("cinder").join("attachments"),
                )
            }
        };
        let paths = Self {
            config: root.join("config.toml"),
            ca_dir: root.join("ca"),
            db: root.join("messages.sqlite"),
            attachments,
            root,
        };
        for dir in [&paths.root, &paths.ca_dir, &paths.attachments] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("impossible de créer {}", dir.display()))?;
        }
        Ok(paths)
    }

    pub fn print(&self) {
        println!("config        : {}", self.config.display());
        println!("certificat CA : {}", self.ca_dir.display());
        println!("messages      : {}", self.db.display());
        println!("pièces jointes: {}", self.attachments.display());
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub proxy: ProxyConfig,
    pub launcher: LauncherConfig,
    pub message_logger: MessageLoggerConfig,
    pub attachments: AttachmentsConfig,
    pub silent_typing: SilentTypingConfig,
    pub mutual_groups: MutualGroupsConfig,
    pub platform_indicators: PlatformIndicatorsConfig,
    pub typing_indicator: TypingIndicatorConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// Port local du proxy (127.0.0.1 uniquement).
    pub port: u16,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self { port: 47815 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    Stable,
    Ptb,
    Canary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchVia {
    /// Lance le lanceur Discord (`%LOCALAPPDATA%\Discord\Discord.exe`).
    Launcher,
    /// Lance directement `phoenix-<version>\Discord.exe`.
    App,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub channel: ReleaseChannel,
    pub launch_via: LaunchVia,
    /// Dossier d'installation Discord, vide = détection automatique.
    pub discord_dir: String,
    /// Ferme Phoenix quand cinder s'arrête (sans le proxy, il ne peut plus se connecter).
    pub close_discord_on_exit: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            channel: ReleaseChannel::Stable,
            launch_via: LaunchVia::App,
            discord_dir: String::new(),
            close_discord_on_exit: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeletedStyle {
    /// Texte en rouge (bloc ```ansi```), comme le MessageLogger de Vencord.
    Ansi,
    /// Contenu d'origine + ligne `-# 🗑️ message supprimé`.
    Subtext,
    /// Contenu dans un bloc ```diff``` (lignes préfixées par `-`).
    Diff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageLoggerConfig {
    pub enabled: bool,
    pub log_edits: bool,
    pub log_deletes: bool,
    /// N'enregistre pas tes propres messages (tu peux toujours supprimer les tiens).
    pub ignore_self: bool,
    pub ignore_bots: bool,
    /// Enregistre aussi les messages des serveurs (sinon MP et groupes seulement).
    pub log_guilds: bool,
    pub deleted_style: DeletedStyle,
    /// Nombre maximum d'anciennes versions affichées sous un message modifié.
    pub max_history: usize,
    /// Durée de conservation des messages ni modifiés ni supprimés.
    pub retention_days: u32,
    /// Durée de conservation des messages modifiés ou supprimés.
    pub log_retention_days: u32,
    pub ignored_channels: Vec<String>,
    pub ignored_guilds: Vec<String>,
}

impl Default for MessageLoggerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            log_edits: true,
            log_deletes: true,
            ignore_self: true,
            ignore_bots: false,
            log_guilds: true,
            deleted_style: DeletedStyle::Ansi,
            max_history: 5,
            retention_days: 14,
            log_retention_days: 180,
            ignored_channels: Vec::new(),
            ignored_guilds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachmentsConfig {
    /// Garde une copie des pièces jointes affichées pour les revoir après suppression.
    pub cache: bool,
    /// Télécharge tout de suite les pièces jointes reçues en MP et en groupe.
    pub prefetch_dms: bool,
    /// Pareil pour les serveurs (gourmand).
    pub prefetch_guilds: bool,
    pub max_file_mb: u64,
    pub max_cache_mb: u64,
}

impl Default for AttachmentsConfig {
    fn default() -> Self {
        Self {
            cache: true,
            prefetch_dms: true,
            prefetch_guilds: false,
            max_file_mb: 25,
            max_cache_mb: 2048,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SilentTypingConfig {
    pub enabled: bool,
}

impl Default for SilentTypingConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MutualGroupsFormat {
    /// Mentions de salon cliquables (`<#id>`).
    Mentions,
    /// Liens masqués vers le groupe.
    Links,
    /// Noms en texte simple.
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MutualGroupsConfig {
    pub enabled: bool,
    pub format: MutualGroupsFormat,
}

impl Default for MutualGroupsConfig {
    fn default() -> Self {
        Self { enabled: true, format: MutualGroupsFormat::Mentions }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformStyle {
    /// Icônes juste après le pseudo (messages, liste des MP, membres).
    Name,
    /// Icônes au début du statut personnalisé.
    Status,
    Both,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlatformIndicatorsConfig {
    /// Affiche 💻 / 📱 / 🌐 / 🎮 selon les appareils connectés.
    pub enabled: bool,
    pub style: PlatformStyle,
}

impl Default for PlatformIndicatorsConfig {
    fn default() -> Self {
        Self { enabled: true, style: PlatformStyle::Name }
    }
}

impl PlatformIndicatorsConfig {
    pub fn on_name(&self) -> bool {
        self.enabled && matches!(self.style, PlatformStyle::Name | PlatformStyle::Both)
    }

    pub fn on_status(&self) -> bool {
        self.enabled && matches!(self.style, PlatformStyle::Status | PlatformStyle::Both)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TypingIndicatorConfig {
    /// Affiche « ✍️ écrit… » dans la liste des MP quand quelqu'un t'écrit.
    pub dms: bool,
    /// Ajoute ✍️ devant le nom d'un groupe quand quelqu'un y écrit.
    pub groups: bool,
}

impl Default for TypingIndicatorConfig {
    fn default() -> Self {
        Self { dms: true, groups: true }
    }
}

impl Config {
    /// Lit la config, ou l'écrit avec les valeurs par défaut si elle n'existe pas.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("lecture de {}", path.display()))?;
            let cfg: Config = toml::from_str(&text)
                .with_context(|| format!("config invalide : {}", path.display()))?;
            Ok(cfg)
        } else {
            let cfg = Config::default();
            std::fs::write(path, cfg.to_toml()?)
                .with_context(|| format!("écriture de {}", path.display()))?;
            Ok(cfg)
        }
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

impl MessageLoggerConfig {
    pub fn is_channel_ignored(&self, channel_id: u64) -> bool {
        self.ignored_channels.iter().any(|c| c.trim() == channel_id.to_string())
    }

    pub fn is_guild_ignored(&self, guild_id: u64) -> bool {
        self.ignored_guilds.iter().any(|g| g.trim() == guild_id.to_string())
    }
}
