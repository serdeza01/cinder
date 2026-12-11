//! Configuration (TOML) and file locations.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Where cinder keeps its files.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub config: PathBuf,
    pub ca_dir: PathBuf,
    pub db: PathBuf,
    pub attachments: PathBuf,
    /// Install state (backed-up shortcuts, autostart…).
    pub install_state: PathBuf,
}

impl Paths {
    /// `%APPDATA%\cinder` for config, certificate and message history,
    /// `%LOCALAPPDATA%\cinder\attachments` for the attachment cache.
    /// `CINDER_HOME` puts everything in one folder (tests).
    pub fn resolve() -> Result<Self> {
        let (root, attachments) = match std::env::var_os("CINDER_HOME") {
            Some(home) => {
                let root = PathBuf::from(home);
                let att = root.join("attachments");
                (root, att)
            }
            None => {
                let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
                let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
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
            install_state: root.join("install.json"),
            attachments,
            root,
        };
        for dir in [&paths.root, &paths.ca_dir, &paths.attachments] {
            std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        Ok(paths)
    }

    pub fn print(&self) {
        println!("config       : {}", self.config.display());
        println!("certificate  : {}", self.ca_dir.display());
        println!("messages     : {}", self.db.display());
        println!("attachments  : {}", self.attachments.display());
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: GeneralConfig,
    pub proxy: ProxyConfig,
    pub launcher: LauncherConfig,
    pub message_logger: MessageLoggerConfig,
    pub attachments: AttachmentsConfig,
    pub silent_typing: SilentTypingConfig,
    pub typing_indicator: TypingIndicatorConfig,
    pub platform_indicators: PlatformIndicatorsConfig,
    pub mutual_groups: MutualGroupsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// If Discord Phoenix is started without cinder (link, update, old
    /// shortcut…), restart it through cinder.
    pub auto_attach: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self { auto_attach: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// Local proxy port (127.0.0.1 only).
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
    /// `phoenix-<version>\Discord.exe` directly (recommended).
    App,
    /// The Discord launcher (it may drop the proxy settings).
    Launcher,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub channel: ReleaseChannel,
    pub launch_via: LaunchVia,
    /// Discord install folder, empty = auto-detect.
    pub discord_dir: String,
    /// When cinder quits, restart Discord without cinder so it keeps working.
    pub restart_discord_on_quit: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            channel: ReleaseChannel::Stable,
            launch_via: LaunchVia::App,
            discord_dir: String::new(),
            restart_discord_on_quit: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeletedStyle {
    /// Original text in a card with a red bar (no code block).
    Embed,
    /// Red text in an ```ansi``` code block.
    Ansi,
    /// Original text followed by a small "deleted" line.
    Subtext,
    /// ```diff``` code block.
    Diff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageLoggerConfig {
    pub enabled: bool,
    pub log_edits: bool,
    pub log_deletes: bool,
    /// Do not log your own messages (you can still delete yours).
    pub ignore_self: bool,
    pub ignore_bots: bool,
    /// Also log server messages (otherwise DMs and group DMs only).
    pub log_guilds: bool,
    pub deleted_style: DeletedStyle,
    /// Tint images of deleted messages in red.
    pub tint_deleted_attachments: bool,
    /// Maximum number of previous versions shown under an edited message.
    pub max_history: usize,
    /// How long messages that were never edited or deleted are kept.
    pub retention_days: u32,
    /// How long edited or deleted messages are kept.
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
            deleted_style: DeletedStyle::Embed,
            tint_deleted_attachments: true,
            max_history: 5,
            retention_days: 14,
            log_retention_days: 180,
            ignored_channels: Vec::new(),
            ignored_guilds: Vec::new(),
        }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachmentsConfig {
    /// Keep a copy of attachments so they stay visible once deleted.
    pub cache: bool,
    /// Download DM and group DM attachments as soon as they arrive.
    pub prefetch_dms: bool,
    /// Same for servers (uses more disk space).
    pub prefetch_guilds: bool,
    pub max_file_mb: u64,
    pub max_cache_mb: u64,
}

impl Default for AttachmentsConfig {
    fn default() -> Self {
        Self { cache: true, prefetch_dms: true, prefetch_guilds: false, max_file_mb: 25, max_cache_mb: 2048 }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TypingIndicatorConfig {
    /// Show "✍️ typing…" in the DM list when someone is typing to you.
    pub dms: bool,
    /// Put ✍️ before a group DM name when someone is typing in it.
    pub groups: bool,
}

impl Default for TypingIndicatorConfig {
    fn default() -> Self {
        Self { dms: true, groups: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformStyle {
    /// Icons right after the name (messages, DM list, member list).
    Name,
    /// Icons at the start of the custom status.
    Status,
    Both,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlatformIndicatorsConfig {
    /// Show 💻 / 📱 / 🌐 / 🎮 for the devices people are using.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MutualGroupsFormat {
    /// Clickable channel mentions (`<#id>`).
    Mentions,
    /// Masked links to the group.
    Links,
    /// Plain names.
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MutualGroupsConfig {
    pub enabled: bool,
    pub format: MutualGroupsFormat,
    /// Groups listed before "… and N more".
    pub max_listed: usize,
}

impl Default for MutualGroupsConfig {
    fn default() -> Self {
        Self { enabled: true, format: MutualGroupsFormat::Mentions, max_listed: 10 }
    }
}

const HEADER: &str = "\
# cinder configuration.
# Most options can be toggled from the tray icon menu.
# Changes made here are applied the next time cinder starts.

";

impl Config {
    /// Reads the config, or writes the defaults if it does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            let cfg: Config = toml::from_str(&text).with_context(|| format!("invalid config: {}", path.display()))?;
            Ok(cfg)
        } else {
            let cfg = Config::default();
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = format!("{HEADER}{}", self.to_toml()?);
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}
