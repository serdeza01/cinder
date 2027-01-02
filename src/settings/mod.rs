//! The mods users can turn on or off, from the tray menu, the settings page or
//! `!cinder on|off <mod>`, and how a change of settings is applied.

pub mod catalog;
pub mod history;
pub mod scopes;
pub mod web;

pub use catalog::{Category, Mod};

use crate::config::Config;
use crate::plugins::presence;
use crate::state::App;

/// Changes the settings, saves them and applies what depends on them right
/// away: everything else reads the settings when it needs them.
pub fn update(app: &App, change: impl FnOnce(&mut Config)) {
    let old = app.cfg();
    app.update_cfg(change);
    let new = app.cfg();
    app.attachments.set_config(new.attachments.clone());
    let (a, b) = (&old.platform_indicators, &new.platform_indicators);
    let (m, n) = (&old.mods, &new.mods);
    let names_changed = m.show_usernames != n.show_usernames
        || m.owner_crown != n.owner_crown
        || m.timeout_duration != n.timeout_duration
        || m.local_nicknames != n.local_nicknames
        || old.local_names.names != new.local_names.names;
    if crate::plugins::status::settings_changed(&old, &new) {
        crate::plugins::status::resend(app);
    }
    if a.enabled != b.enabled || a.style != b.style || names_changed {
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

/// The value of an option, by its path in the settings
/// (`message_logger.log_edits`).
pub fn get_option(cfg: &Config, path: &str) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(cfg).ok()?;
    for key in path.split('.') {
        value = value.get_mut(key)?.take();
    }
    Some(value)
}

/// Changes an option of a mod by its path: only options of the catalog, and
/// only with a value of the right type. Returns whether it changed.
pub fn set_option(app: &App, path: &str, value: serde_json::Value) -> bool {
    if !Mod::all().any(|m| m.info().options.iter().any(|o| o.path == path)) {
        return false;
    }
    let Ok(mut all) = serde_json::to_value(&*app.cfg()) else { return false };
    let mut slot = &mut all;
    for key in path.split('.') {
        match slot.get_mut(key) {
            Some(next) => slot = next,
            None => return false,
        }
    }
    *slot = value;
    match serde_json::from_value::<Config>(all) {
        Ok(new) => {
            replace(app, new);
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn options_change_by_path_with_the_right_type_only() {
        let app = App::for_tests();
        assert_eq!(get_option(&app.cfg(), "message_logger.max_history"), Some(serde_json::json!(5)));
        assert!(set_option(&app, "message_logger.max_history", serde_json::json!(9)));
        assert_eq!(app.cfg().message_logger.max_history, 9);
        assert!(!set_option(&app, "message_logger.max_history", serde_json::json!("nine")), "wrong type");
        assert!(!set_option(&app, "proxy.port", serde_json::json!(1)), "not an option of a mod");
        assert!(!set_option(&app, "nope.nothing", serde_json::json!(1)));
        assert_eq!(app.cfg().message_logger.max_history, 9);
        // Every option of the catalog can be read.
        for m in Mod::all() {
            for o in m.info().options {
                assert!(get_option(&app.cfg(), o.path).is_some(), "{}", o.path);
            }
        }
    }
}
