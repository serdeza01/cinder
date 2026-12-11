//! The mods users can turn on or off, from the tray menu, the settings page or
//! `!cinder on|off <mod>`, and how a change of settings is applied.

pub mod web;

use crate::config::Config;
use crate::plugins::presence;
use crate::state::App;

/// A mod users can turn on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mod {
    MessageLogger,
    Attachments,
    SilentTyping,
    TypingIndicator,
    DeviceIcons,
    MutualGroups,
    CleanLinks,
}

impl Mod {
    pub const ALL: [Mod; 7] = [
        Mod::MessageLogger,
        Mod::Attachments,
        Mod::SilentTyping,
        Mod::TypingIndicator,
        Mod::DeviceIcons,
        Mod::MutualGroups,
        Mod::CleanLinks,
    ];

    /// Name used by `!cinder on|off` and the settings page.
    pub fn id(self) -> &'static str {
        match self {
            Mod::MessageLogger => "logger",
            Mod::Attachments => "attachments",
            Mod::SilentTyping => "silent-typing",
            Mod::TypingIndicator => "typing",
            Mod::DeviceIcons => "devices",
            Mod::MutualGroups => "groups",
            Mod::CleanLinks => "links",
        }
    }

    /// Other names accepted by `!cinder on|off`.
    fn aliases(self) -> &'static [&'static str] {
        match self {
            Mod::MessageLogger => &["messages", "message-logger", "deleted", "edits"],
            Mod::Attachments => &["images", "files"],
            Mod::SilentTyping => &["silent", "silenttyping"],
            Mod::TypingIndicator => &["typing-indicator", "typingindicator"],
            Mod::DeviceIcons => &["device", "platforms", "platform-indicators"],
            Mod::MutualGroups => &["mutual-groups", "mutual"],
            Mod::CleanLinks => &["clean-links", "clearurls", "tracking"],
        }
    }

    /// What it does, as shown in the tray menu.
    pub fn label(self) -> &'static str {
        match self {
            Mod::MessageLogger => "Keep deleted & edited messages",
            Mod::Attachments => "Keep deleted images & files",
            Mod::SilentTyping => "Hide my typing indicator",
            Mod::TypingIndicator => "Show who is typing in my DM list",
            Mod::DeviceIcons => "Show device icons (💻 📱 🌐)",
            Mod::MutualGroups => "Show mutual groups in profiles",
            Mod::CleanLinks => "Remove trackers from links I send",
        }
    }

    pub fn find(name: &str) -> Option<Mod> {
        let name = name.trim().to_ascii_lowercase();
        Mod::ALL.into_iter().find(|m| m.id() == name || m.aliases().contains(&name.as_str()))
    }

    pub fn is_on(self, cfg: &Config) -> bool {
        match self {
            Mod::MessageLogger => cfg.message_logger.enabled,
            Mod::Attachments => cfg.attachments.cache,
            Mod::SilentTyping => cfg.silent_typing.enabled,
            Mod::TypingIndicator => cfg.typing_indicator.dms || cfg.typing_indicator.groups,
            Mod::DeviceIcons => cfg.platform_indicators.enabled,
            Mod::MutualGroups => cfg.mutual_groups.enabled,
            Mod::CleanLinks => cfg.clean_links.enabled,
        }
    }

    pub fn set(self, cfg: &mut Config, on: bool) {
        match self {
            Mod::MessageLogger => cfg.message_logger.enabled = on,
            Mod::Attachments => cfg.attachments.cache = on,
            Mod::SilentTyping => cfg.silent_typing.enabled = on,
            Mod::TypingIndicator => {
                cfg.typing_indicator.dms = on;
                cfg.typing_indicator.groups = on;
            }
            Mod::DeviceIcons => cfg.platform_indicators.enabled = on,
            Mod::MutualGroups => cfg.mutual_groups.enabled = on,
            Mod::CleanLinks => cfg.clean_links.enabled = on,
        }
    }
}

/// Changes the settings, saves them and applies what depends on them right
/// away: everything else reads the settings when it needs them.
pub fn update(app: &App, change: impl FnOnce(&mut Config)) {
    let old = app.cfg();
    app.update_cfg(change);
    let new = app.cfg();
    app.attachments.set_config(new.attachments.clone());
    let (a, b) = (&old.platform_indicators, &new.platform_indicators);
    if a.enabled != b.enabled || a.style != b.style {
        // Names carry the icons: send them again with or without.
        presence::refresh_names(app);
    }
}

/// Replaces the settings with `new`, keeping what cannot change while cinder
/// runs (port, Discord channel and folder).
pub fn replace(app: &App, mut new: Config) {
    let old = app.cfg();
    new.proxy = old.proxy.clone();
    new.launcher = old.launcher.clone();
    update(app, |cfg| *cfg = new);
}

/// Turns a mod on or off.
pub fn set_mod(app: &App, m: Mod, on: bool) {
    update(app, |cfg| m.set(cfg, on));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_mods_by_name_or_alias() {
        assert_eq!(Mod::find("logger"), Some(Mod::MessageLogger));
        assert_eq!(Mod::find(" Silent "), Some(Mod::SilentTyping));
        assert_eq!(Mod::find("mutual"), Some(Mod::MutualGroups));
        assert_eq!(Mod::find("nope"), None);
        for m in Mod::ALL {
            assert_eq!(Mod::find(m.id()), Some(m));
        }
    }

    #[test]
    fn set_and_read_every_mod() {
        let mut cfg = Config::default();
        for m in Mod::ALL {
            m.set(&mut cfg, false);
            assert!(!m.is_on(&cfg), "{m:?}");
            m.set(&mut cfg, true);
            assert!(m.is_on(&cfg), "{m:?}");
        }
    }

    #[test]
    fn replace_keeps_port_and_channel() {
        let app = App::for_tests();
        let port = app.cfg().proxy.port;
        let mut new = Config::default();
        new.proxy.port = 1;
        new.silent_typing.enabled = false;
        replace(&app, new);
        assert_eq!(app.cfg().proxy.port, port);
        assert!(!app.cfg().silent_typing.enabled);
    }
}
