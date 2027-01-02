//! Every mod, once: its name, category, description, how it is turned on or
//! off and its options. The settings page, the tray menu, the panel in Discord
//! (`/cinder`) and `!cinder on|off` are all built from this list.

use serde::Serialize;

use crate::config::Config;

/// Groups of mods, in the order they are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Messages,
    Sending,
    People,
    Status,
    Privacy,
    Extras,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::Messages,
        Category::Sending,
        Category::People,
        Category::Status,
        Category::Privacy,
        Category::Extras,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Category::Messages => "messages",
            Category::Sending => "sending",
            Category::People => "people",
            Category::Status => "status",
            Category::Privacy => "privacy",
            Category::Extras => "extras",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Messages => "Messages",
            Category::Sending => "Sending messages",
            Category::People => "People & profiles",
            Category::Status => "Status & activity",
            Category::Privacy => "Privacy & alerts",
            Category::Extras => "Extras",
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Category::Messages => "💬",
            Category::Sending => "✏️",
            Category::People => "👤",
            Category::Status => "🎮",
            Category::Privacy => "🛡️",
            Category::Extras => "🧪",
        }
    }

    pub fn find(id: &str) -> Option<Category> {
        Category::ALL.into_iter().find(|c| c.id() == id)
    }
}

/// How an option is edited on the settings page.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OptKind {
    Bool,
    Select {
        choices: &'static [(&'static str, &'static str)],
    },
    Number {
        min: i64,
        max: i64,
    },
    Text {
        placeholder: &'static str,
    },
    /// One entry per line (lists of words, rules…).
    Lines {
        placeholder: &'static str,
    },
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct OptionInfo {
    /// Path in the settings (`message_logger.log_edits`).
    pub path: &'static str,
    pub label: &'static str,
    #[serde(flatten)]
    pub kind: OptKind,
}

const fn opt(path: &'static str, label: &'static str, kind: OptKind) -> OptionInfo {
    OptionInfo { path, label, kind }
}

const BOOL: OptKind = OptKind::Bool;

pub struct ModInfo {
    /// Name used by `!cinder on|off`, the settings page and the panel.
    pub id: &'static str,
    /// Short name (buttons, lists).
    pub name: &'static str,
    /// What it does, in a few words (tray menu).
    pub label: &'static str,
    pub description: &'static str,
    pub category: Category,
    pub aliases: &'static [&'static str],
    pub get: fn(&Config) -> bool,
    pub set: fn(&mut Config, bool),
    pub options: &'static [OptionInfo],
    /// Shown next to mods that use an outside service or go against Discord's rules more than the others.
    pub warning: Option<&'static str>,
}

/// A mod users can turn on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mod(usize);

impl std::fmt::Debug for ModInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id)
    }
}

impl Mod {
    pub fn all() -> impl Iterator<Item = Mod> {
        (0..MODS.len()).map(Mod)
    }

    pub fn in_category(category: Category) -> impl Iterator<Item = Mod> {
        Mod::all().filter(move |m| m.info().category == category)
    }

    pub fn info(self) -> &'static ModInfo {
        &MODS[self.0]
    }

    pub fn id(self) -> &'static str {
        self.info().id
    }

    pub fn name(self) -> &'static str {
        self.info().name
    }

    pub fn label(self) -> &'static str {
        self.info().label
    }

    pub fn find(name: &str) -> Option<Mod> {
        let name = name.trim().to_ascii_lowercase();
        Mod::all().find(|m| m.id() == name || m.info().aliases.contains(&name.as_str()))
    }

    pub fn is_on(self, cfg: &Config) -> bool {
        (self.info().get)(cfg)
    }

    pub fn set(self, cfg: &mut Config, on: bool) {
        (self.info().set)(cfg, on)
    }
}

/// Every mod. Add new ones here: everything else follows.
pub static MODS: &[ModInfo] = &[
    ModInfo {
        id: "logger",
        name: "Message logger",
        label: "Keep deleted & edited messages",
        description: "Deleted messages stay visible in red, edited ones show their previous versions in grey. Ghost pings are flagged 👻.",
        category: Category::Messages,
        aliases: &["messages", "message-logger", "deleted", "edits"],
        get: |c| c.message_logger.enabled,
        set: |c, on| c.message_logger.enabled = on,
        options: &[
            opt("message_logger.log_deletes", "Keep deleted messages", BOOL),
            opt("message_logger.log_edits", "Show previous versions of edited messages", BOOL),
            opt("message_logger.log_guilds", "In servers too (not only DMs and groups)", BOOL),
            opt("message_logger.log_own", "Keep my own messages too", BOOL),
            opt("message_logger.ignore_bots", "Ignore bots", BOOL),
            opt("message_logger.flag_ghost_pings", "Flag ghost pings (deleted messages that mentioned me)", BOOL),
            opt(
                "message_logger.deleted_style",
                "Deleted messages look like",
                OptKind::Select {
                    choices: &[
                        ("ansi", "Red text"),
                        ("embed", "Card with a red bar"),
                        ("subtext", "Normal text + small note"),
                        ("diff", "Diff block"),
                    ],
                },
            ),
            opt("message_logger.max_history", "Previous versions shown", OptKind::Number { min: 1, max: 50 }),
            opt(
                "message_logger.log_retention_days",
                "Keep deleted & edited messages for (days)",
                OptKind::Number { min: 1, max: 3650 },
            ),
        ],
        warning: None,
    },
    ModInfo {
        id: "attachments",
        name: "Deleted attachments",
        label: "Keep deleted images & files",
        description: "Images and files of deleted messages stay visible, tinted red.",
        category: Category::Messages,
        aliases: &["images", "files"],
        get: |c| c.attachments.cache,
        set: |c, on| c.attachments.cache = on,
        options: &[
            opt("message_logger.tint_deleted_attachments", "Tint deleted images red", BOOL),
            opt("attachments.prefetch_dms", "Save attachments of DMs and groups as they arrive", BOOL),
            opt("attachments.prefetch_guilds", "Same for servers (uses more disk space)", BOOL),
            opt("attachments.max_file_mb", "Largest file kept (MB)", OptKind::Number { min: 1, max: 500 }),
            opt("attachments.max_cache_mb", "Disk space used at most (MB)", OptKind::Number { min: 50, max: 100_000 }),
        ],
        warning: None,
    },
    ModInfo {
        id: "silent-typing",
        name: "Silent typing",
        label: "Hide my typing indicator",
        description: "Others don't see “is typing…” when you write.",
        category: Category::Privacy,
        aliases: &["silent", "silenttyping"],
        get: |c| c.silent_typing.enabled,
        set: |c, on| c.silent_typing.enabled = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "typing",
        name: "Typing indicator",
        label: "Show who is typing in my DM list",
        description: "✍️ shows who is typing to you, right in your DM list.",
        category: Category::People,
        aliases: &["typing-indicator", "typingindicator"],
        get: |c| c.typing_indicator.dms || c.typing_indicator.groups,
        set: |c, on| {
            c.typing_indicator.dms = on;
            c.typing_indicator.groups = on;
        },
        options: &[
            opt("typing_indicator.dms", "In DMs (“✍️ typing…” status)", BOOL),
            opt("typing_indicator.groups", "In group DMs (✍️ before the name)", BOOL),
        ],
        warning: None,
    },
    ModInfo {
        id: "devices",
        name: "Device icons",
        label: "Show device icons (💻 📱 🌐)",
        description: "💻 📱 🌐 🎮 after a name show which devices someone is using.",
        category: Category::People,
        aliases: &["device", "platforms", "platform-indicators"],
        get: |c| c.platform_indicators.enabled,
        set: |c, on| c.platform_indicators.enabled = on,
        options: &[opt(
            "platform_indicators.style",
            "Where",
            OptKind::Select { choices: &[("name", "After the name"), ("status", "In the custom status"), ("both", "Both")] },
        )],
        warning: None,
    },
    ModInfo {
        id: "groups",
        name: "Mutual groups",
        label: "Show mutual groups in profiles",
        description: "Profiles list the group DMs you share with someone. Click a group to open it.",
        category: Category::People,
        aliases: &["mutual-groups", "mutual"],
        get: |c| c.mutual_groups.enabled,
        set: |c, on| c.mutual_groups.enabled = on,
        options: &[
            opt(
                "mutual_groups.format",
                "Groups are shown as",
                OptKind::Select { choices: &[("mentions", "Clickable groups"), ("links", "Links"), ("text", "Plain names")] },
            ),
            opt("mutual_groups.max_listed", "Groups listed before “more”", OptKind::Number { min: 1, max: 100 }),
        ],
        warning: None,
    },
    ModInfo {
        id: "dm-groups",
        name: "DM groups",
        label: "Sort your DMs into groups",
        description: "Your private chats in your own groups, in Discord's DM list: name them, colour them, fold them, and drag chats where you want. Only on this computer: Discord and your contacts never know. Windows only.",
        category: Category::People,
        aliases: &["pin-dms", "pindms", "dm-folders"],
        get: |c| c.overlay.dm_groups,
        set: |c, on| c.overlay.dm_groups = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "links",
        name: "Clean links",
        label: "Remove trackers from links I send",
        description: "Tracking parameters (utm_*, fbclid, YouTube and Spotify si=…) are removed from the links you send or edit. Nothing else changes.",
        category: Category::Sending,
        aliases: &["clean-links", "clearurls", "tracking"],
        get: |c| c.clean_links.enabled,
        set: |c, on| c.clean_links.enabled = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "reply-ping",
        name: "No reply ping",
        label: "Replies don't ping the author",
        description: "Replies you send don't mention the person you reply to. Mention them yourself when you want to.",
        category: Category::Sending,
        aliases: &["noreplymention", "no-reply-mention"],
        get: |c| c.mods.no_reply_mention,
        set: |c, on| c.mods.no_reply_mention = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "text-replace",
        name: "Text replace",
        label: "Replace words as I send them",
        description: "Your own rules change your messages as you send them: `teh => the`, or `/regex/ => text` for a regular expression. Code is left alone.",
        category: Category::Sending,
        aliases: &["textreplace", "replace"],
        get: |c| c.mods.text_replace,
        set: |c, on| c.mods.text_replace = on,
        options: &[opt(
            "text_replace.rules",
            "Rules, one per line",
            OptKind::Lines { placeholder: "teh => the\n/\\bu\\b/ => you" },
        )],
        warning: None,
    },
    ModInfo {
        id: "timestamps",
        name: "Send timestamps",
        label: "[18:30] becomes everyone's local time",
        description: "Write [18:30], [18h], [24/12 18:30], [2026-12-24 18:30] or [in 2h]: it is sent as a Discord timestamp, shown in each person's own time zone.",
        category: Category::Sending,
        aliases: &["sendtimestamps", "time"],
        get: |c| c.mods.send_timestamps,
        set: |c, on| c.mods.send_timestamps = on,
        options: &[opt(
            "timestamps.style",
            "Shown as",
            OptKind::Select {
                choices: &[
                    ("auto", "Automatic (time, or date and time)"),
                    ("t", "16:20"),
                    ("T", "16:20:30"),
                    ("d", "20/04/2021"),
                    ("D", "20 April 2021"),
                    ("f", "20 April 2021 16:20"),
                    ("F", "Tuesday, 20 April 2021 16:20"),
                    ("R", "in 2 hours"),
                ],
            },
        )],
        warning: None,
    },
    ModInfo {
        id: "tags",
        name: "Tags",
        label: ";;name inserts my saved texts",
        description: "Save texts under a name, then type ;;name in a message to insert it. /cinder tags lists them.",
        category: Category::Sending,
        aliases: &["customcommands", "snippets"],
        get: |c| c.mods.tags,
        set: |c, on| c.mods.tags = on,
        options: &[opt(
            "tags.tags",
            "Tags, one per line (name: text, \\n for a new line)",
            OptKind::Lines { placeholder: "hi: Hello there!\nsig: -- sent from my PC" },
        )],
        warning: None,
    },
    ModInfo {
        id: "unindent",
        name: "Unindent code",
        label: "Remove extra indentation from code blocks",
        description: "Code blocks you paste lose the indentation shared by all their lines.",
        category: Category::Sending,
        aliases: &[],
        get: |c| c.mods.unindent,
        set: |c, on| c.mods.unindent = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "anonymise",
        name: "Anonymous file names",
        label: "Random names for files I send",
        description: "Files you send get a random name with the same extension (IMG_2041.jpg → 3fa8c01d2e.jpg).",
        category: Category::Sending,
        aliases: &["anonymisefilenames", "anonymize"],
        get: |c| c.mods.anonymise_files,
        set: |c, on| c.mods.anonymise_files = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "fake-nitro",
        name: "Fake Nitro",
        label: "Send any emoji or sticker as an image",
        description: "Without Nitro, custom emojis from other servers and stickers you cannot use are sent as images.",
        category: Category::Sending,
        aliases: &["fakenitro", "nitro"],
        get: |c| c.mods.fake_nitro,
        set: |c, on| c.mods.fake_nitro = on,
        options: &[
            opt("fake_nitro.emoji_size", "Emoji size (pixels)", OptKind::Number { min: 16, max: 512 }),
            opt(
                "fake_nitro.unlock_picker",
                "Pretend to have Nitro: every emoji in the picker, and the higher stream qualities may unlock (not tested; Discord may refuse them, and other Nitro features fail)",
                BOOL,
            ),
        ],
        warning: Some("Goes against Discord's rules more than most mods (like Vencord's Fake Nitro)."),
    },
    ModInfo {
        id: "filters",
        name: "Message filters",
        label: "My own rules for the messages I receive",
        description: "One rule per line, `text => action` (or `/regex/ => action`): hide, spoiler, notify, mark, or a text that replaces the match (`darn => d**n`). Your own messages are never filtered, and the message logger keeps the original text.",
        category: Category::Messages,
        aliases: &["filter", "rules"],
        get: |c| c.mods.message_filters,
        set: |c, on| c.mods.message_filters = on,
        options: &[opt(
            "filters.rules",
            "Rules, one per line",
            OptKind::Lines { placeholder: "free nitro => hide\n/spoilers?/ => spoiler\nmy name => notify\ndarn => d**n" },
        )],
        warning: None,
    },
    ModInfo {
        id: "no-blocked",
        name: "Hide blocked people",
        label: "Messages of blocked people disappear",
        description: "Messages from people you blocked disappear completely, instead of “1 blocked message”.",
        category: Category::Messages,
        aliases: &["noblockedmessages", "blocked"],
        get: |c| c.mods.no_blocked_messages,
        set: |c, on| c.mods.no_blocked_messages = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "likely-spam",
        name: "Show likely spam",
        label: "Show messages Discord hides as spam",
        description: "Messages from people Discord marks as likely spammers are shown like the others.",
        category: Category::Messages,
        aliases: &["ilovespam", "spam"],
        get: |c| c.mods.show_likely_spam,
        set: |c, on| c.mods.show_likely_spam = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "spoilers",
        name: "Reveal spoilers",
        label: "Show spoilers right away",
        description: "Spoiler text and spoiler images are shown without clicking.",
        category: Category::Messages,
        aliases: &["revealallspoilers", "spoiler"],
        get: |c| c.mods.reveal_spoilers,
        set: |c, on| c.mods.reveal_spoilers = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "link-previews",
        name: "Message link previews",
        label: "Links to messages show a preview",
        description: "When someone posts a link to a Discord message, a preview of that message appears under it.",
        category: Category::Messages,
        aliases: &["messagelinkembeds", "previews"],
        get: |c| c.mods.message_link_embeds,
        set: |c, on| c.mods.message_link_embeds = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "fix-missing",
        name: "Fix missing replies",
        label: "Load replies and mentions Phoenix could not show",
        description: "“Original message was deleted or could not be loaded” and @unknown-user are loaded from Discord when possible.",
        category: Category::Messages,
        aliases: &["validreply", "validuser"],
        get: |c| c.mods.fix_missing,
        set: |c, on| c.mods.fix_missing = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "usernames",
        name: "Show usernames",
        label: "Names show the username too",
        description: "Nicknames and display names are followed by the username: “Bob (bob_1998)”.",
        category: Category::People,
        aliases: &["showmeyourname", "username"],
        get: |c| c.mods.show_usernames,
        set: |c, on| c.mods.show_usernames = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "nicknames",
        name: "Local nicknames",
        label: "My own nicknames for people",
        description: "Give people a nickname only you see: right-click them → Apps → cinder → About them → My nickname for them.",
        category: Category::People,
        aliases: &["editusers", "nickname"],
        get: |c| c.mods.local_nicknames,
        set: |c, on| c.mods.local_nicknames = on,
        options: &[opt("local_names.names", "Nicknames, one per line (user id: nickname)", OptKind::Lines { placeholder: "123456789012345678: Mom" })],
        warning: None,
    },
    ModInfo {
        id: "crown",
        name: "Owner crown",
        label: "👑 after the server owner's name",
        description: "The owner of a server gets 👑 after their name in that server (not in DMs or other servers), even in big servers.",
        category: Category::People,
        aliases: &["forceownercrown", "owner"],
        get: |c| c.mods.owner_crown,
        set: |c, on| c.mods.owner_crown = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "timeouts",
        name: "Timeout duration",
        label: "⏳ shows how long a timeout lasts",
        description: "People in timeout get ⏳ and the time left after their name (⏳2h).",
        category: Category::People,
        aliases: &["showtimeoutduration", "timeout"],
        get: |c| c.mods.timeout_duration,
        set: |c, on| c.mods.timeout_duration = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "voice-profile",
        name: "Voice channel in profiles",
        label: "Profiles show the voice channel",
        description: "Profiles show the voice channel the person is in (🔊), when cinder knows it.",
        category: Category::People,
        aliases: &["uservoiceshow", "voice"],
        get: |c| c.mods.voice_in_profile,
        set: |c, on| c.mods.voice_in_profile = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "name-history",
        name: "Name history",
        label: "Profiles show previous names",
        description: "cinder remembers the names people use, and profiles show the ones they used before (📜).",
        category: Category::People,
        aliases: &["names"],
        get: |c| c.mods.name_history,
        set: |c, on| c.mods.name_history = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "no-themes",
        name: "No profile themes",
        label: "Remove Nitro colors from profiles",
        description: "Other people's profiles lose their Nitro colors and effects.",
        category: Category::People,
        aliases: &["noprofilethemes"],
        get: |c| c.mods.no_profile_themes,
        set: |c, on| c.mods.no_profile_themes = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "fake-themes",
        name: "Fake profile themes",
        label: "Show colors hidden in bios",
        description: "Shows the profile colors that Vencord users hide in their bio (FakeProfileThemes), as if they had Nitro.",
        category: Category::People,
        aliases: &["fakeprofilethemes"],
        get: |c| c.mods.fake_profile_themes,
        set: |c, on| c.mods.fake_profile_themes = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "removal-alerts",
        name: "Removal alerts",
        label: "Notify me when I'm removed",
        description: "A notification when a friend removes you, or when you are removed from a group or a server.",
        category: Category::Privacy,
        aliases: &["relationshipnotifier", "relationships"],
        get: |c| c.mods.relationship_notifier,
        set: |c, on| c.mods.relationship_notifier = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "login-alerts",
        name: "New login alerts",
        label: "Notify me of new logins",
        description: "A notification when your account logs in on another device or browser.",
        category: Category::Privacy,
        aliases: &["bettersessions", "sessions"],
        get: |c| c.mods.new_session_alerts,
        set: |c, on| c.mods.new_session_alerts = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "keywords",
        name: "Keyword alerts",
        label: "Notify me when a word is said",
        description: "A notification when a message contains one of your words, even in muted servers.",
        category: Category::Privacy,
        aliases: &["keywordnotify", "highlights"],
        get: |c| c.mods.keyword_alerts,
        set: |c, on| c.mods.keyword_alerts = on,
        options: &[opt("keywords.words", "Words, one per line", OptKind::Lines { placeholder: "my name\nmy project" })],
        warning: None,
    },
    ModInfo {
        id: "ghost-alerts",
        name: "Ghost ping alerts",
        label: "Notify me of ghost pings",
        description: "A notification when someone mentions you, then deletes the message (needs the message logger).",
        category: Category::Privacy,
        aliases: &["ghostpings"],
        get: |c| c.mods.ghost_ping_alerts,
        set: |c, on| c.mods.ghost_ping_alerts = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "online-alerts",
        name: "Online alerts",
        label: "Tell me when chosen people come online",
        description: "A notification when someone you chose comes online. Choose them with right-click → Apps → cinder → About them → Online alerts. Someone back within 90 seconds is not announced again; while you are in Do not disturb, cinder tells you who came online when you leave it. For people who are not your friends, Discord only sends their status in servers (when Phoenix shows the server's members).",
        category: Category::Privacy,
        aliases: &["online", "friend-online"],
        get: |c| c.mods.online_alerts,
        set: |c, on| c.mods.online_alerts = on,
        options: &[
            opt(
                "online_alerts.people",
                "People, one per line: their user id, then # and a name",
                OptKind::Lines { placeholder: "123456789012345678  # Alex" },
            ),
            opt("online_alerts.quiet_in_dnd", "Not while I'm in Do not disturb", BOOL),
        ],
        warning: None,
    },
    ModInfo {
        id: "hide-activity",
        name: "Hide my activity",
        label: "Hide what I play or listen to",
        description: "Others don't see the games, music or streams you choose to hide. Your custom status stays.",
        category: Category::Status,
        aliases: &["gameactivitytoggle", "ignoreactivities"],
        get: |c| c.mods.hide_activity,
        set: |c, on| c.mods.hide_activity = on,
        options: &[
            opt("activity.hide_games", "Games", BOOL),
            opt("activity.hide_music", "Music (Spotify, “Listening to…”)", BOOL),
            opt("activity.hide_other", "Streaming and watching", BOOL),
        ],
        warning: None,
    },
    ModInfo {
        id: "custom-activity",
        name: "Custom activity",
        label: "Show an activity of my choice",
        description: "Show “Playing…”, “Listening to…”, “Watching…” or “Competing in…” whatever you want. Quick way: /cinder activity.",
        category: Category::Status,
        aliases: &["customrpc", "rpc", "activity"],
        get: |c| c.mods.custom_rpc,
        set: |c, on| c.mods.custom_rpc = on,
        options: &[
            opt(
                "rpc.kind",
                "Kind",
                OptKind::Select {
                    choices: &[("playing", "Playing"), ("listening", "Listening to"), ("watching", "Watching"), ("competing", "Competing in")],
                },
            ),
            opt("rpc.name", "Name", OptKind::Text { placeholder: "Minecraft" }),
            opt("rpc.details", "First line", OptKind::Text { placeholder: "Building a castle" }),
            opt("rpc.state", "Second line", OptKind::Text { placeholder: "With friends" }),
            opt("rpc.show_elapsed", "Show for how long", BOOL),
        ],
        warning: None,
    },
    ModInfo {
        id: "auto-dnd",
        name: "Do not disturb in game",
        label: "Do not disturb while I play",
        description: "When a game is detected and you are online, your status becomes Do Not Disturb (or the one you choose) until you stop.",
        category: Category::Status,
        aliases: &["autodndwhileplaying", "dnd"],
        get: |c| c.mods.auto_dnd,
        set: |c, on| c.mods.auto_dnd = on,
        options: &[opt(
            "dnd.status",
            "Status while playing",
            OptKind::Select { choices: &[("dnd", "Do Not Disturb"), ("idle", "Idle"), ("invisible", "Invisible")] },
        )],
        warning: None,
    },
    ModInfo {
        id: "never-idle",
        name: "Never idle",
        label: "Don't go idle by myself",
        description: "Discord no longer sets you Idle after some time without activity. Idle chosen by hand still works.",
        category: Category::Status,
        aliases: &["customidle", "idle"],
        get: |c| c.mods.never_idle,
        set: |c, on| c.mods.never_idle = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "music",
        name: "Music presence",
        label: "Show what I listen to (Last.fm, ListenBrainz)",
        description: "Shows “Listening to…” with the track you play, from your Last.fm or ListenBrainz account (checked every 30 seconds).",
        category: Category::Status,
        aliases: &["musicrichpresence", "lastfm", "listenbrainz"],
        get: |c| c.mods.music_presence,
        set: |c, on| c.mods.music_presence = on,
        options: &[
            opt("music.service", "Service", OptKind::Select { choices: &[("listenbrainz", "ListenBrainz"), ("lastfm", "Last.fm")] }),
            opt("music.username", "Your username there", OptKind::Text { placeholder: "username" }),
            opt("music.lastfm_api_key", "Last.fm API key (Last.fm only, free on last.fm/api)", OptKind::Text { placeholder: "" }),
        ],
        warning: Some("Asks Last.fm or ListenBrainz what you listen to: your username there is sent to them."),
    },
    ModInfo {
        id: "no-track",
        name: "NoTrack",
        label: "Block Discord's tracking",
        description: "Discord's analytics (“science”) and Phoenix's crash reports (Sentry) are blocked before they leave your computer.",
        category: Category::Privacy,
        aliases: &["notrack", "telemetry", "analytics"],
        get: |c| c.mods.no_track,
        set: |c, on| c.mods.no_track = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "no-promotions",
        name: "No promotions",
        label: "Hide Nitro offers and Quests",
        description: "Nitro offers and Quests promotions come back empty.",
        category: Category::Privacy,
        aliases: &["promotions", "quests", "nonitroupsell"],
        get: |c| c.mods.block_promotions,
        set: |c, on| c.mods.block_promotions = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "translate",
        name: "Translate",
        label: "Translate messages (right-click → Apps)",
        description: "Right-click a message → Apps → cinder → Translate shows it in your language (Google Translate).",
        category: Category::Extras,
        aliases: &["translation"],
        get: |c| c.mods.translate,
        set: |c, on| c.mods.translate = on,
        options: &[opt("translate.target", "Translate to (language code: en, fr, es, de…)", OptKind::Text { placeholder: "en" })],
        warning: Some("The text of the message you translate is sent to Google Translate."),
    },
    ModInfo {
        id: "original-images",
        name: "Original images",
        label: "Images in original quality",
        description: "Images load at their original resolution instead of a smaller copy (uses more data).",
        category: Category::Extras,
        aliases: &["fiximagesquality", "quality"],
        get: |c| c.mods.original_images,
        set: |c, on| c.mods.original_images = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "always-animate",
        name: "Always animate",
        label: "Animated avatars always move",
        description: "Animated avatars and icons move all the time, not only on hover (when Phoenix asks for a still picture).",
        category: Category::Extras,
        aliases: &["alwaysanimate", "animate"],
        get: |c| c.mods.always_animate,
        set: |c, on| c.mods.always_animate = on,
        options: &[],
        warning: None,
    },
    ModInfo {
        id: "new-server",
        name: "New server settings",
        label: "Mute the servers I join",
        description: "Servers you join get your settings right away: muted, no @everyone, mentions only.",
        category: Category::Extras,
        aliases: &["newguildsettings"],
        get: |c| c.mods.new_server_settings,
        set: |c, on| c.mods.new_server_settings = on,
        options: &[
            opt("new_server.mute", "Mute the server", BOOL),
            opt("new_server.suppress_everyone", "Ignore @everyone and @here", BOOL),
            opt("new_server.suppress_roles", "Ignore role mentions", BOOL),
            opt("new_server.mentions_only", "Notify me only when mentioned", BOOL),
        ],
        warning: None,
    },
    ModInfo {
        id: "narrator",
        name: "Voice narrator",
        label: "A voice reads who joins my voice channel",
        description: "Your computer's voice says who joins, leaves or moves out of the voice channel you are in.",
        category: Category::Extras,
        aliases: &["vcnarrator"],
        get: |c| c.mods.vc_narrator,
        set: |c, on| c.mods.vc_narrator = on,
        options: &[
            opt("narrator.joins", "Who joins", BOOL),
            opt("narrator.leaves", "Who leaves", BOOL),
            opt("narrator.moves", "Who moves to another channel", BOOL),
        ],
        warning: None,
    },
    ModInfo {
        id: "dearrow",
        name: "DeArrow",
        label: "Less sensational YouTube titles",
        description: "YouTube previews get the title and thumbnail chosen by DeArrow's community instead of clickbait.",
        category: Category::Extras,
        aliases: &["clickbait"],
        get: |c| c.mods.dearrow,
        set: |c, on| c.mods.dearrow = on,
        options: &[],
        warning: Some("Asks DeArrow (sponsor.ajay.app) about the YouTube videos posted in your chats."),
    },
    ModInfo {
        id: "usrbg",
        name: "USRBG banners",
        label: "Free banners from USRBG",
        description: "Profiles without a banner show the one their owner uploaded to USRBG, like Vencord's USRBG.",
        category: Category::People,
        aliases: &["banners"],
        get: |c| c.mods.usrbg,
        set: |c, on| c.mods.usrbg = on,
        options: &[],
        warning: Some("Downloads USRBG's list of banners and the pictures from its servers."),
    },
    ModInfo {
        id: "reviewdb",
        name: "ReviewDB",
        label: "Profiles show ReviewDB reviews",
        description: "Profiles show the latest reviews people left on ReviewDB. To write one: right-click someone → Apps → cinder → About them → Write a review (the first time, cinder connects to ReviewDB with your Discord account, like Vencord).",
        category: Category::People,
        aliases: &["reviews"],
        get: |c| c.mods.review_db,
        set: |c, on| c.mods.review_db = on,
        options: &[],
        warning: Some("Asks ReviewDB (manti.vendicated.dev) about the profiles you open."),
    },
    ModInfo {
        id: "hidden-channels",
        name: "Show hidden channels",
        label: "List channels I cannot see, with 🔒",
        description: "Channels you have no access to are listed with 🔒, in their place. Discord now hides the name of most of them: those show as “🔒 hidden”. Their messages stay out of reach. Discord loads your servers in full when this mod is on, so it starts a little slower.",
        category: Category::Extras,
        aliases: &["showhiddenchannels", "hidden"],
        get: |c| c.mods.show_hidden_channels,
        set: |c, on| c.mods.show_hidden_channels = on,
        options: &[],
        warning: Some("Goes against Discord's rules more than most mods (like Vencord's ShowHiddenChannels). Applies when Discord reconnects."),
    },
    ModInfo {
        id: "experiments",
        name: "Experiments",
        label: "Unlock Discord's experiments",
        description: "Phoenix is told your account is Discord staff, which may show experiments and developer options. Applies when Discord reconnects.",
        category: Category::Extras,
        aliases: &["staff", "devtools"],
        get: |c| c.mods.experiments,
        set: |c, on| c.mods.experiments = on,
        options: &[],
        warning: Some("Goes against Discord's rules more than most mods. Changing experiments can break Phoenix: use with care."),
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_found() {
        let mut seen = std::collections::HashSet::new();
        for m in Mod::all() {
            assert!(seen.insert(m.id()), "duplicate id {}", m.id());
            assert_eq!(Mod::find(m.id()), Some(m));
            for alias in m.info().aliases {
                assert!(seen.insert(alias), "alias {alias} is used twice");
            }
        }
        assert_eq!(Mod::find(" Silent "), Mod::find("silent-typing"));
        assert_eq!(Mod::find("nope"), None);
    }

    #[test]
    fn set_and_read_every_mod() {
        let mut cfg = Config::default();
        for m in Mod::all() {
            m.set(&mut cfg, false);
            assert!(!m.is_on(&cfg), "{}", m.id());
            m.set(&mut cfg, true);
            assert!(m.is_on(&cfg), "{}", m.id());
        }
    }

    #[test]
    fn option_paths_exist_in_the_settings() {
        let cfg = serde_json::to_value(Config::default()).unwrap();
        for m in Mod::all() {
            for o in m.info().options {
                let found = o.path.split('.').try_fold(&cfg, |v, key| v.get(key));
                assert!(found.is_some(), "{}: no setting {}", m.id(), o.path);
            }
        }
    }

    #[test]
    fn every_category_is_used_or_empty_on_purpose() {
        for c in Category::ALL {
            assert_eq!(Category::find(c.id()), Some(c));
        }
    }
}
