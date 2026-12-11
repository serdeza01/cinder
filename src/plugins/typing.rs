//! Typing visible dans la liste des MP et des groupes (façon TypingIndicator).
//!
//! - MP : la présence de la personne est renvoyée à Phoenix avec le statut
//!   « ✍️ écrit… », puis restaurée.
//! - Groupe : le salon est renvoyé avec « ✍️ » devant son nom, puis restauré.
//!   Les groupes renommés sont notés en base pour être réparés après un arrêt brutal.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing::debug;

use crate::plugins::{mutual_groups, presence};
use crate::state::App;
use crate::util::snowflake;

/// Discord renvoie TYPING_START toutes les ~8 s tant que la personne écrit.
const TYPING_TTL: Duration = Duration::from_secs(10);

pub fn on_typing_start(app: &Arc<App>, d: &Value) {
    let cfg = &app.cfg.typing_indicator;
    if d.get("guild_id").is_some_and(|g| !g.is_null()) {
        return;
    }
    let (Some(channel), Some(user)) = (snowflake(&d["channel_id"]), snowflake(&d["user_id"])) else { return };
    if app.self_id() == Some(user) {
        return;
    }

    let (is_group, first_in_channel, new_typer) = {
        let mut s = app.session.lock().unwrap();
        let is_group = s.group_dms.contains_key(&channel);
        if (is_group && !cfg.groups) || (!is_group && !cfg.dms) {
            return;
        }
        let users = s.typing.entry(channel).or_default();
        let first = users.is_empty();
        let new = users.insert(user, Instant::now() + TYPING_TTL).is_none();
        (is_group, first, new)
    };

    if is_group {
        if first_in_channel {
            rename_group(app, channel, true);
        }
    } else if new_typer {
        app.inject("PRESENCE_UPDATE", presence::presence_event(app, user));
    }

    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(TYPING_TTL + Duration::from_millis(250)).await;
        let expired = {
            let s = app.session.lock().unwrap();
            s.typing
                .get(&channel)
                .and_then(|users| users.get(&user))
                .is_some_and(|deadline| *deadline <= Instant::now())
        };
        if expired {
            stop(&app, channel, user);
        }
    });
}

/// La personne a envoyé son message : elle n'écrit plus.
pub fn on_message_create(app: &Arc<App>, d: &Value) {
    if let (Some(channel), Some(user)) = (snowflake(&d["channel_id"]), snowflake(&d["author"]["id"])) {
        stop(app, channel, user);
    }
}

pub fn stop(app: &Arc<App>, channel: u64, user: u64) {
    let (removed, channel_done, is_group) = {
        let mut s = app.session.lock().unwrap();
        let is_group = s.group_dms.contains_key(&channel);
        let Some(users) = s.typing.get_mut(&channel) else { return };
        let removed = users.remove(&user).is_some();
        let done = users.is_empty();
        if done {
            s.typing.remove(&channel);
        }
        (removed, done, is_group)
    };
    if !removed {
        return;
    }
    if is_group {
        if channel_done {
            rename_group(app, channel, false);
        }
    } else {
        app.inject("PRESENCE_UPDATE", presence::presence_event(app, user));
    }
}

/// Renvoie le groupe à Phoenix avec (ou sans) « ✍️ » devant son nom.
fn rename_group(app: &App, channel: u64, typing: bool) {
    let raw = {
        let s = app.session.lock().unwrap();
        s.group_dms.get(&channel).and_then(|g| {
            let mut raw = g.raw.clone()?;
            if typing {
                let label = mutual_groups::group_label(&s, g);
                raw["name"] = Value::String(format!("✍️ {label}"));
            }
            Some(raw)
        })
    };
    if let Some(raw) = raw {
        app.inject("CHANNEL_UPDATE", raw);
    } else if typing {
        return;
    }
    if let Err(e) = app.store.set_group_renamed(channel, typing) {
        debug!("typing (groupe) : {e}");
    }
}

/// Après un arrêt brutal, remet le vrai nom des groupes restés avec « ✍️ ».
/// À appeler une fois la liste des groupes chargée et le gateway prêt.
pub fn restore_renamed_groups(app: &App) {
    if app.injector.lock().unwrap().is_none() {
        return;
    }
    let Ok(ids) = app.store.renamed_groups() else { return };
    let typing_now: Vec<u64> = app.session.lock().unwrap().typing.keys().copied().collect();
    for id in ids {
        if !typing_now.contains(&id) {
            rename_group(app, id, false);
        }
    }
}
