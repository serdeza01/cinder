//! Configuration (TOML) and file locations.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Base data folder and attachment cache folder of the platform.
#[cfg(windows)]
fn platform_dirs() -> Result<(PathBuf, PathBuf)> {
    let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok((PathBuf::from(appdata).join("cinder"), PathBuf::from(local).join("cinder").join("attachments")))
}

/// Base data folder and attachment cache folder of the platform.
#[cfg(not(windows))]
fn platform_dirs() -> Result<(PathBuf, PathBuf)> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    Ok((home.join("Library/Application Support/cinder"), home.join("Library/Caches/cinder/attachments")))
}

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
    /// Discord PTB and Canary get their own subfolder (`ptb`, `canary`) for
    /// config and history; the certificate and the attachment cache are shared.
    /// `CINDER_HOME` puts everything in one folder (tests).
    pub fn resolve(channel: ReleaseChannel) -> Result<Self> {
        let (base, attachments) = match std::env::var_os("CINDER_HOME") {
            Some(home) => {
                let root = PathBuf::from(home);
                let att = root.join("attachments");
                (root, att)
            }
            None => platform_dirs()?,
        };
        let root = match channel.folder() {
            Some(sub) => base.join(sub),
            None => base.clone(),
        };
        let paths = Self {
            config: root.join("config.toml"),
            ca_dir: base.join("ca"),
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
    pub clean_links: CleanLinksConfig,
    pub updates: UpdatesConfig,
    pub mods: ModsConfig,
    pub text_replace: TextReplaceConfig,
    pub timestamps: TimestampsConfig,
    pub tags: TagsConfig,
    pub fake_nitro: FakeNitroConfig,
    pub local_names: LocalNamesConfig,
    pub keywords: KeywordsConfig,
    pub activity: ActivityConfig,
    pub rpc: RpcConfig,
    pub dnd: DndConfig,
    pub music: MusicConfig,
    pub new_server: NewServerConfig,
    pub translate: TranslateConfig,
    pub narrator: NarratorConfig,
    pub per_server: PerServerConfig,
    pub filters: FiltersConfig,
    pub online_alerts: OnlineAlertsConfig,
    pub overlay: OverlayConfig,
}

/// The layer over Discord (Windows): cinder's own buttons and panels drawn
/// over Phoenix's window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    /// cinder's button in Discord's top bar, with its panel.
    pub enabled: bool,
    /// A tag on the messages cinder kept a previous version of, or kept
    /// after their deletion: click it for the versions.
    pub history_tags: bool,
    /// cinder's own DM list over Discord's, with your groups.
    pub dm_groups: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self { enabled: true, history_tags: true, dm_groups: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// If Discord Phoenix is started without cinder (link, update, old
    /// shortcut…), restart it through cinder.
    pub auto_attach: bool,
    /// After installing or updating cinder, a short message from its app in
    /// the first chat you open: what's new and how to open the menu.
    pub welcome_messages: bool,
    /// cinder's messages in Discord (the panel, reminders…) use Discord's
    /// newer layout: boxes with sections and buttons beside the text.
    pub rich_panels: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self { auto_attach: true, welcome_messages: true, rich_panels: true }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    Stable,
    Ptb,
    Canary,
}

impl ReleaseChannel {
    pub const ALL: [ReleaseChannel; 3] = [ReleaseChannel::Stable, ReleaseChannel::Ptb, ReleaseChannel::Canary];

    /// Subfolder of cinder's data for this channel (none for Stable).
    pub fn folder(self) -> Option<&'static str> {
        match self {
            ReleaseChannel::Stable => None,
            ReleaseChannel::Ptb => Some("ptb"),
            ReleaseChannel::Canary => Some("canary"),
        }
    }

    /// Name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            ReleaseChannel::Stable => "Discord",
            ReleaseChannel::Ptb => "Discord PTB",
            ReleaseChannel::Canary => "Discord Canary",
        }
    }

    /// Value for the `--channel` option.
    pub fn arg(self) -> &'static str {
        match self {
            ReleaseChannel::Stable => "stable",
            ReleaseChannel::Ptb => "ptb",
            ReleaseChannel::Canary => "canary",
        }
    }

    /// Each channel has its own cinder instance, so its own port.
    pub fn default_port(self) -> u16 {
        match self {
            ReleaseChannel::Stable => 47815,
            ReleaseChannel::Ptb => 47816,
            ReleaseChannel::Canary => 47817,
        }
    }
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
    /// Also keep your own messages (edits and deletions). Replaces
    /// `ignore_self`, which an older config file may still contain.
    pub log_own: bool,
    pub ignore_bots: bool,
    /// Also log server messages (otherwise DMs and group DMs only).
    pub log_guilds: bool,
    pub deleted_style: DeletedStyle,
    /// Tint images of deleted messages in red.
    pub tint_deleted_attachments: bool,
    /// Mark deleted messages that mentioned you ("👻 ghost ping").
    pub flag_ghost_pings: bool,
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
            log_own: true,
            ignore_bots: false,
            log_guilds: true,
            deleted_style: DeletedStyle::Ansi,
            tint_deleted_attachments: true,
            flag_ghost_pings: true,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanLinksConfig {
    /// Remove tracking parameters (utm_*, fbclid, si…) from the links you send.
    pub enabled: bool,
}

impl Default for CleanLinksConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    /// Look for new versions of cinder on GitHub (a few seconds after it
    /// starts, then every 6 hours).
    pub check: bool,
    /// Windows: download new versions in the background and install them
    /// when Discord is closed or when cinder starts.
    pub auto_install: bool,
    /// Also get pre-releases (betas), to try new versions before everyone.
    pub beta: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check: true, auto_install: true, beta: false }
    }
}

/// On/off switches of the mods that have no options of their own (their
/// options, when they have some, have their own section).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModsConfig {
    /// Replies don't mention the author of the replied message.
    pub no_reply_mention: bool,
    /// Your find → replace rules ([text_replace]).
    pub text_replace: bool,
    /// Removes the common indentation of code blocks you send.
    pub unindent: bool,
    /// `[18:30]` becomes a timestamp everyone sees in their own time zone.
    pub send_timestamps: bool,
    /// Gives random names to the files you send.
    pub anonymise_files: bool,
    /// `;;name` becomes the text saved under that name ([tags]).
    pub tags: bool,
    /// Emojis and stickers you cannot use are sent as images ([fake_nitro]).
    pub fake_nitro: bool,
    /// Notification when a friend removes you, or you are removed from a group or a server.
    pub relationship_notifier: bool,
    /// Notification when your account logs in on a new device.
    pub new_session_alerts: bool,
    /// Messages of people you blocked disappear completely.
    pub no_blocked_messages: bool,
    /// Shows messages Discord hides as coming from likely spammers.
    pub show_likely_spam: bool,
    /// Names show the username too: "Nick (username)".
    pub show_usernames: bool,
    /// 👑 after the name of the server owner.
    pub owner_crown: bool,
    /// ⏳ and the time left after the name of people in timeout.
    pub timeout_duration: bool,
    /// Spoilers are shown right away.
    pub reveal_spoilers: bool,
    /// Removes the Nitro colors of other people's profiles.
    pub no_profile_themes: bool,
    /// Your own nicknames for people ([local_names]).
    pub local_nicknames: bool,
    /// Shows the profile colors hidden in bios by Vencord's FakeProfileThemes.
    pub fake_profile_themes: bool,
    /// A link to a message shows a preview of it.
    pub message_link_embeds: bool,
    /// Loads replied messages and mentioned users Phoenix could not show.
    pub fix_missing: bool,
    /// Profiles show the voice channel the person is in.
    pub voice_in_profile: bool,
    /// Notification when a message contains one of your keywords ([keywords]).
    pub keyword_alerts: bool,
    /// Profiles show the names someone used before.
    pub name_history: bool,
    /// Notification when someone mentions you and deletes the message.
    pub ghost_ping_alerts: bool,
    /// Hides some of your activities from others ([activity]).
    pub hide_activity: bool,
    /// Shows an activity of your choice ([rpc]).
    pub custom_rpc: bool,
    /// Do not disturb while you play ([dnd]).
    pub auto_dnd: bool,
    /// Discord does not set you idle by itself.
    pub never_idle: bool,
    /// What you listen to on Last.fm or ListenBrainz ([music]).
    pub music_presence: bool,
    /// Blocks Discord's analytics ("science") and crash reports (Sentry).
    pub no_track: bool,
    /// Hides Nitro offers and Quests promotions.
    pub block_promotions: bool,
    /// Images load in their original quality.
    pub original_images: bool,
    /// Animated avatars and icons always move.
    pub always_animate: bool,
    /// Settings applied to servers you join ([new_server]).
    pub new_server_settings: bool,
    /// A voice reads who joins or leaves your voice channel.
    pub vc_narrator: bool,
    /// Translate messages from the right-click menu ([translate]).
    pub translate: bool,
    /// YouTube embeds get DeArrow's title and thumbnail.
    pub dearrow: bool,
    /// Profiles without a banner get their USRBG banner.
    pub usrbg: bool,
    /// Profiles show their ReviewDB reviews.
    pub review_db: bool,
    /// Channels you cannot see are listed with a lock.
    pub show_hidden_channels: bool,
    /// Phoenix is told you are Discord staff (experiments).
    pub experiments: bool,
    /// Your own rules for the messages you receive ([filters]).
    pub message_filters: bool,
    /// A notification when people you chose come online ([online_alerts]).
    pub online_alerts: bool,
}

impl Default for ModsConfig {
    fn default() -> Self {
        Self {
            no_reply_mention: false,
            text_replace: true,
            unindent: true,
            send_timestamps: true,
            anonymise_files: false,
            tags: true,
            fake_nitro: false,
            relationship_notifier: true,
            new_session_alerts: true,
            no_blocked_messages: false,
            show_likely_spam: false,
            show_usernames: false,
            owner_crown: false,
            timeout_duration: true,
            reveal_spoilers: false,
            no_profile_themes: false,
            local_nicknames: true,
            fake_profile_themes: true,
            message_link_embeds: true,
            fix_missing: true,
            voice_in_profile: true,
            keyword_alerts: false,
            name_history: true,
            ghost_ping_alerts: true,
            hide_activity: false,
            custom_rpc: false,
            auto_dnd: false,
            never_idle: false,
            music_presence: false,
            no_track: true,
            block_promotions: true,
            original_images: false,
            always_animate: false,
            new_server_settings: false,
            vc_narrator: false,
            translate: true,
            dearrow: false,
            usrbg: false,
            review_db: false,
            show_hidden_channels: false,
            experiments: false,
            message_filters: false,
            online_alerts: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityConfig {
    pub hide_games: bool,
    pub hide_music: bool,
    /// Streaming and watching.
    pub hide_other: bool,
}

impl Default for ActivityConfig {
    fn default() -> Self {
        Self { hide_games: true, hide_music: false, hide_other: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RpcConfig {
    /// "playing", "listening", "watching" or "competing".
    pub kind: String,
    pub name: String,
    pub details: String,
    pub state: String,
    /// Shows for how long it has been going.
    pub show_elapsed: bool,
}

impl Default for RpcConfig {
    fn default() -> Self {
        Self {
            kind: "playing".into(),
            name: String::new(),
            details: String::new(),
            state: String::new(),
            show_elapsed: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DndConfig {
    /// Status while you play: "dnd", "idle" or "invisible".
    pub status: String,
}

impl Default for DndConfig {
    fn default() -> Self {
        Self { status: "dnd".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicConfig {
    /// "listenbrainz" or "lastfm".
    pub service: String,
    pub username: String,
    /// Last.fm only (free, from last.fm/api).
    pub lastfm_api_key: String,
}

impl Default for MusicConfig {
    fn default() -> Self {
        Self { service: "listenbrainz".into(), username: String::new(), lastfm_api_key: String::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NewServerConfig {
    pub mute: bool,
    pub suppress_everyone: bool,
    pub suppress_roles: bool,
    /// Notifications for mentions only.
    pub mentions_only: bool,
}

impl Default for NewServerConfig {
    fn default() -> Self {
        Self { mute: true, suppress_everyone: true, suppress_roles: true, mentions_only: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateConfig {
    /// Language code to translate to ("en", "fr", "es"…).
    pub target: String,
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self { target: "en".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NarratorConfig {
    pub joins: bool,
    pub leaves: bool,
    pub moves: bool,
}

impl Default for NarratorConfig {
    fn default() -> Self {
        Self { joins: true, leaves: true, moves: true }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FiltersConfig {
    /// One rule per line: `text => action` or `/regex/ => action`. Actions:
    /// hide, spoiler, notify, mark, or a text that replaces the match.
    pub rules: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OnlineAlertsConfig {
    /// One person per line: their user id, optionally followed by `# name`.
    pub people: Vec<String>,
    /// No notification while you are in Do not disturb.
    pub quiet_in_dnd: bool,
}

impl Default for OnlineAlertsConfig {
    fn default() -> Self {
        Self { people: Vec::new(), quiet_in_dnd: true }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PerServerConfig {
    /// Mods turned off in one server or chat only. One line each:
    /// `server or chat id: mod, mod`, optionally followed by `# name`.
    pub off: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalNamesConfig {
    /// One per line: `user id: nickname`.
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KeywordsConfig {
    /// Words that trigger a notification (case does not matter).
    pub words: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TextReplaceConfig {
    /// One rule per line: `find => replace`, or `/regex/ => replace`.
    pub rules: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TimestampsConfig {
    /// "auto" (time, or date and time), or a Discord style: t, T, d, D, f, F, R.
    pub style: String,
}

impl Default for TimestampsConfig {
    fn default() -> Self {
        Self { style: "auto".into() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TagsConfig {
    /// One per line: `name: text` (`\n` for a new line).
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FakeNitroConfig {
    /// Size of emojis sent as images, in pixels.
    pub emoji_size: u32,
    /// Make Phoenix believe you have Nitro, so that its emoji picker shows
    /// every emoji. Other Nitro features then fail.
    pub unlock_picker: bool,
}

impl Default for FakeNitroConfig {
    fn default() -> Self {
        Self { emoji_size: 48, unlock_picker: false }
    }
}

const HEADER: &str = "\
# cinder configuration.
# Most options can be toggled from the tray icon menu.
# Changes made here are applied the next time cinder starts.

";

impl Config {
    /// Default configuration of a release channel (its own port).
    pub fn for_channel(channel: ReleaseChannel) -> Self {
        let mut cfg = Config::default();
        cfg.proxy.port = channel.default_port();
        cfg.launcher.channel = channel;
        cfg
    }

    /// Reads the config of a channel, or writes its defaults if it does not exist.
    pub fn load_or_create(path: &Path, channel: ReleaseChannel) -> Result<Self> {
        if path.exists() {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            let mut cfg: Config =
                toml::from_str(&text).with_context(|| format!("invalid config: {}", path.display()))?;
            cfg.launcher.channel = channel;
            Ok(cfg)
        } else {
            let cfg = Config::for_channel(channel);
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.file_text()?).with_context(|| format!("writing {}", path.display()))
    }

    /// The config file's text: a short header, then every setting.
    pub fn file_text(&self) -> Result<String> {
        Ok(format!("{HEADER}{}", self.to_toml()?))
    }

    /// Reads settings exported from cinder (or its config file). Refuses other
    /// TOML files, which would otherwise read as "every setting by default".
    pub fn from_exported(text: &str) -> Result<Self> {
        let table: toml::Table = toml::from_str(text).context("this is not a TOML file")?;
        const SECTIONS: [&str; 4] = ["mods", "message_logger", "proxy", "launcher"];
        if !SECTIONS.iter().any(|s| table.contains_key(*s)) {
            anyhow::bail!("this is not a cinder settings file");
        }
        Ok(toml::from_str(text)?)
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_config_reads_back_the_same() {
        let mut cfg = Config::for_channel(ReleaseChannel::Ptb);
        cfg.tags.tags = vec!["hi: hello \"there\"\\nsecond line".into()];
        cfg.text_replace.rules = vec!["/b(r)uh/ => $1".into(), "a => b".into()];
        cfg.local_names.names = vec!["123: Ami 😀".into()];
        cfg.fake_nitro.emoji_size = 64;
        let text = format!("{HEADER}{}", cfg.to_toml().unwrap());
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.to_toml().unwrap(), cfg.to_toml().unwrap());
        assert_eq!(back.proxy.port, ReleaseChannel::Ptb.default_port());
        assert_eq!(back.local_names.names, cfg.local_names.names);
    }

    #[test]
    fn exported_settings_import_back_and_other_files_are_refused() {
        let mut cfg = Config::default();
        cfg.tags.tags = vec!["brb: be right back".into()];
        let back = Config::from_exported(&cfg.file_text().unwrap()).unwrap();
        assert_eq!(back.tags.tags, cfg.tags.tags);
        assert!(Config::from_exported("").is_err());
        assert!(Config::from_exported("[package]\nname = \"x\"").is_err());
        assert!(Config::from_exported("not = [toml").is_err());
    }

    #[test]
    fn older_and_partial_configs_still_load() {
        // Written by hand the way cinder 0.5 wrote its file, with a missing
        // section and an unknown one: defaults fill the gaps.
        let text = "\
# cinder configuration.
[proxy]
port = 47815

[mods]
no_track = true

[tags]
tags = [
    \"brb: be right back\",
]

[some_future_section]
x = 1
";
        let cfg: Config = toml::from_str(text).unwrap();
        assert_eq!(cfg.proxy.port, 47815);
        assert_eq!(cfg.tags.tags, vec!["brb: be right back".to_string()]);
        assert_eq!(cfg.timestamps.style, "auto");
    }
}
