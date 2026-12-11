//! Typing silencieux : Phoenix signale « est en train d'écrire » avec
//! `POST /channels/{id}/typing`. Le proxy répond lui-même 204 sans rien
//! transmettre à Discord, donc personne ne voit l'indicateur.

use tracing::info;

use crate::state::App;

pub fn should_block(app: &App, channel_id: u64) -> bool {
    if !app.cfg.silent_typing.enabled {
        return false;
    }
    info!("typing silencieux : indicateur bloqué (salon {channel_id})");
    true
}
