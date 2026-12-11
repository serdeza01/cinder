//! Mods turned off in some servers or chats only (`[per_server]` in the
//! config, or the "This server" buttons of the panel in Discord).
//!
//! One line per server or chat: `id: mod, mod`, optionally followed by
//! `# name` as a reminder. A mod turned off in a server is off in all of its
//! channels.

use std::sync::Arc;

use crate::config::Config;
use crate::settings::Mod;
use crate::state::App;

/// Mods that can be turned off in one server or chat: the ones that act on
/// the messages of a chat.
pub const SCOPABLE: [&str; 19] = [
    "logger",
    "filters",
    "ghost-alerts",
    "keywords",
    "spoilers",
    "no-blocked",
    "likely-spam",
    "link-previews",
    "fix-missing",
    "dearrow",
    "silent-typing",
    "links",
    "reply-ping",
    "text-replace",
    "timestamps",
    "tags",
    "unindent",
    "anonymise",
    "fake-nitro",
];

struct Line<'a> {
    place: u64,
    mods: Vec<&'a str>,
    name: &'a str,
}

fn parse(line: &str) -> Option<Line<'_>> {
    let (body, name) = match line.split_once('#') {
        Some((body, name)) => (body, name.trim()),
        None => (line, ""),
    };
    let (id, mods) = body.split_once(':')?;
    let place = id.trim().parse().ok()?;
    Some(Line { place, mods: mods.split(',').map(str::trim).filter(|m| !m.is_empty()).collect(), name })
}

/// Mods turned off in this server or chat (its own line only).
pub fn off_in(cfg: &Config, place: u64) -> Vec<String> {
    cfg.per_server
        .off
        .iter()
        .filter_map(|l| parse(l))
        .filter(|l| l.place == place)
        .flat_map(|l| l.mods.into_iter().map(String::from))
        .collect()
}

/// The settings as they apply in a chat: the mods turned off there, or in
/// its server, are off. `guild` comes from the event when it has one;
/// otherwise it is looked up, so never call this while holding the session.
pub fn config_here(app: &App, channel: Option<u64>, guild: Option<u64>) -> Arc<Config> {
    let cfg = app.cfg();
    let Some(channel) = channel else { return cfg };
    if cfg.per_server.off.is_empty() {
        return cfg;
    }
    let mut off = off_in(&cfg, channel);
    if let Some(guild) = guild.or_else(|| crate::plugins::guilds::guild_id(app, channel)) {
        off.extend(off_in(&cfg, guild));
    }
    let mods: Vec<Mod> =
        off.iter().filter(|id| SCOPABLE.contains(&id.as_str())).filter_map(|id| Mod::find(id)).collect();
    if mods.is_empty() {
        return cfg;
    }
    let mut local = (*cfg).clone();
    for m in mods {
        m.set(&mut local, false);
    }
    Arc::new(local)
}

/// Turns a mod off in a server or chat, or back on. `name` is written next to
/// the id as a reminder (the earlier one is kept when it is empty).
pub fn set(app: &App, place: u64, name: &str, mod_id: &str, off: bool) {
    super::update(app, |cfg| {
        let mut mods = off_in(cfg, place);
        let old_name = cfg
            .per_server
            .off
            .iter()
            .filter_map(|l| parse(l))
            .find(|l| l.place == place && !l.name.is_empty())
            .map(|l| l.name.to_string())
            .unwrap_or_default();
        mods.retain(|m| m != mod_id);
        if off {
            mods.push(mod_id.to_string());
        }
        cfg.per_server.off.retain(|l| parse(l).is_none_or(|l| l.place != place));
        if mods.is_empty() {
            return;
        }
        let name = name.replace(['#', '\n'], "");
        let name = if name.trim().is_empty() { old_name } else { name.trim().to_string() };
        let mut line = format!("{place}: {}", mods.join(", "));
        if !name.is_empty() {
            line.push_str(&format!("  # {name}"));
        }
        cfg.per_server.off.push(line);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopable_mods_exist() {
        for id in SCOPABLE {
            assert!(Mod::find(id).is_some_and(|m| m.id() == id), "{id}");
        }
    }

    #[test]
    fn a_mod_off_in_a_server_is_off_in_its_chats_only() {
        let app = App::for_tests();
        assert!(app.cfg().message_logger.enabled);
        set(&app, 42, "My server", "logger", true);
        set(&app, 7, "", "tags", true);
        assert_eq!(app.cfg().per_server.off, vec!["42: logger  # My server".to_string(), "7: tags".to_string()]);
        // In a channel of server 42.
        assert!(!config_here(&app, Some(1), Some(42)).message_logger.enabled);
        assert!(config_here(&app, Some(1), Some(42)).mods.tags || !app.cfg().mods.tags);
        // Elsewhere, and outside any chat.
        assert!(config_here(&app, Some(1), Some(43)).message_logger.enabled);
        assert!(config_here(&app, None, Some(42)).message_logger.enabled);
        // Chat 7 itself.
        assert!(!config_here(&app, Some(7), None).mods.tags);
        // Back on: the line goes away, the name stays while other mods are off.
        set(&app, 42, "", "keywords", true);
        set(&app, 42, "", "logger", false);
        assert_eq!(off_in(&app.cfg(), 42), vec!["keywords".to_string()]);
        assert!(app.cfg().per_server.off.iter().any(|l| l == "42: keywords  # My server"));
        set(&app, 42, "", "keywords", false);
        assert!(off_in(&app.cfg(), 42).is_empty());
    }

    #[test]
    fn other_mods_and_bad_lines_are_ignored() {
        let app = App::for_tests();
        crate::settings::update(&app, |c| {
            c.per_server.off = vec!["not a line".into(), "5: narrator, logger".into(), "x: logger".into()];
        });
        let here = config_here(&app, Some(5), None);
        assert!(!here.message_logger.enabled);
        assert_eq!(here.mods.vc_narrator, app.cfg().mods.vc_narrator, "only chat mods can be turned off in one place");
    }
}
