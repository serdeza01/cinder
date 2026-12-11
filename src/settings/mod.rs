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
}
