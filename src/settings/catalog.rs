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
    pub const ALL: [Category; 6] =
        [Category::Messages, Category::Sending, Category::People, Category::Status, Category::Privacy, Category::Extras];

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
// Text and Lines are for the mods with free-form options (next pull requests).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OptKind {
    Bool,
    Select { choices: &'static [(&'static str, &'static str)] },
    Number { min: i64, max: i64 },
    Text { placeholder: &'static str },
    /// One entry per line (lists of words, rules…).
    Lines { placeholder: &'static str },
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
            opt("message_logger.ignore_self", "Ignore my own messages", BOOL),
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
