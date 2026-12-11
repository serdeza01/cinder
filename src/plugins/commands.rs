//! Oublier l'historique du message logger.
//!
//! Phoenix ne permet pas d'ajouter une entrée au clic droit. À la place :
//! - réagir 🗑️ à un message supprimé ou modifié l'oublie (la réaction n'est
//!   jamais envoyée à Discord) ;
//! - `!cinder clear` oublie tout l'historique du salon, `!cinder clear all`
//!   celui de partout. Le message n'est jamais envoyé : Phoenix affiche la
//!   réponse de cinder quelques secondes, puis elle disparaît.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde_json::{json, Value};
use tracing::info;

use crate::state::App;
use crate::store::Stored;
use crate::util::snowflake;

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const PREFIX: &str = "!cinder";
/// Temps d'affichage de la réponse d'une commande.
const REPLY_TTL: Duration = Duration::from_secs(6);

pub fn is_trash_emoji(emoji: &str) -> bool {
    emoji.trim_end_matches('\u{fe0f}') == "🗑"
}

pub fn is_command(content: &str) -> bool {
    let c = content.trim_start();
    c == PREFIX || c.starts_with("!cinder ")
}

/// Remet le message tel que Discord le connaît dans l'affichage de Phoenix.
fn refresh_view(app: &App, stored: &Stored) {
    let mut d = json!({ "id": stored.id.to_string(), "channel_id": stored.channel_id.to_string() });
    if let Some(guild) = stored.json.get("guild_id").filter(|g| !g.is_null()) {
        d["guild_id"] = guild.clone();
    }
    if stored.deleted {
        if let Some(list) = stored.json["attachments"].as_array() {
            for a in list {
                if let Some(id) = snowflake(&a["id"]) {
                    app.attachments.remove(id);
                }
            }
        }
        app.inject("MESSAGE_DELETE", d);
    } else {
        let mut msg = stored.json.clone();
        msg["content"] = Value::String(stored.content.clone());
        app.inject("MESSAGE_UPDATE", msg);
    }
}

/// Oublie un message s'il a un historique (supprimé ou modifié).
pub fn forget_message(app: &App, id: u64) -> Result<bool> {
    let Some(stored) = app.store.get(id)? else { return Ok(false) };
    if !stored.deleted && app.store.history(id)?.is_empty() {
        return Ok(false);
    }
    app.store.forget(id)?;
    refresh_view(app, &stored);
    info!("🧹 historique d'un message oublié (salon {})", stored.channel_id);
    Ok(true)
}

/// Retire la réaction 🗑️ que Phoenix a ajoutée de lui-même à l'écran.
pub fn remove_own_reaction(app: &App, channel_id: u64, message_id: u64, emoji: &str) {
    let Some(me) = app.self_id() else { return };
    app.inject(
        "MESSAGE_REACTION_REMOVE",
        json!({
            "user_id": me.to_string(),
            "channel_id": channel_id.to_string(),
            "message_id": message_id.to_string(),
            "emoji": { "id": null, "name": emoji },
            "burst": false,
            "type": 0,
        }),
    );
}

fn forget_all(app: &App, channel: Option<u64>) -> Result<usize> {
    let list = app.store.logged(channel, 5000)?;
    for (stored, _) in &list {
        app.store.forget(stored.id)?;
        refresh_view(app, stored);
    }
    Ok(list.len())
}

/// Exécute une commande `!cinder …` et renvoie le texte de la réponse.
pub fn run(app: &App, channel_id: u64, content: &str) -> Result<String> {
    let args: Vec<String> = content.split_whitespace().skip(1).map(str::to_lowercase).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match args.as_slice() {
        ["clear"] | ["clear", "salon"] => {
            let n = forget_all(app, Some(channel_id))?;
            info!("🧹 !cinder clear : {n} message(s) oublié(s)");
            format!("🧹 cinder : {n} message(s) supprimé(s) ou modifié(s) oublié(s) dans ce salon.")
        }
        ["clear", "all"] | ["clear", "tout"] => {
            let n = forget_all(app, None)?;
            info!("🧹 !cinder clear all : {n} message(s) oublié(s)");
            format!("🧹 cinder : {n} message(s) supprimé(s) ou modifié(s) oublié(s) partout.")
        }
        _ => "cinder : `!cinder clear` oublie l'historique de ce salon, `!cinder clear all` celui de partout. \
              Réagis 🗑️ à un message pour oublier juste celui-là."
            .to_string(),
    })
}

fn next_snowflake() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(DISCORD_EPOCH_MS);
    ((ms.saturating_sub(DISCORD_EPOCH_MS)) << 22) | (COUNTER.fetch_add(1, Ordering::Relaxed) & 0x3f_ffff)
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Message renvoyé à Phoenix à la place de l'envoi : il affiche la réponse de
/// cinder, puis disparaît au bout de quelques secondes.
pub fn reply(app: &Arc<App>, channel_id: u64, text: &str, nonce: Value) -> Value {
    let id = next_snowflake();
    let author = {
        let s = app.session.lock().unwrap();
        s.self_user.clone().unwrap_or_else(|| {
            json!({ "id": s.self_id.unwrap_or_default().to_string(), "username": "cinder", "discriminator": "0" })
        })
    };
    let msg = json!({
        "id": id.to_string(),
        "channel_id": channel_id.to_string(),
        "type": 0,
        "content": text,
        "author": author,
        "attachments": [],
        "embeds": [],
        "mentions": [],
        "mention_roles": [],
        "mention_everyone": false,
        "pinned": false,
        "tts": false,
        "timestamp": now_rfc3339(),
        "edited_timestamp": null,
        "flags": 0,
        "components": [],
        "nonce": nonce,
    });
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(REPLY_TTL).await;
        app.inject("MESSAGE_DELETE", json!({ "id": id.to_string(), "channel_id": channel_id.to_string() }));
    });
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_trash_and_commands() {
        assert!(is_trash_emoji("🗑️"));
        assert!(is_trash_emoji("🗑"));
        assert!(!is_trash_emoji("👍"));
        assert!(is_command("!cinder clear"));
        assert!(is_command("  !cinder"));
        assert!(!is_command("!cinderella"));
        assert!(!is_command("salut !cinder"));
    }

    #[test]
    fn forgets_logged_messages_only() {
        let app = App::for_tests();
        let msg = |id: &str, c: &str| json!({"id": id, "channel_id": "10", "content": c, "author": {"id": "5", "username": "bob"}});
        app.store.observe(&msg("1", "a")).unwrap();
        app.store.observe(&msg("2", "b")).unwrap();
        app.store.observe(&msg("2", "b2")).unwrap();
        app.store.observe(&msg("3", "c")).unwrap();
        app.store.mark_deleted(3).unwrap();

        assert!(!forget_message(&app, 1).unwrap(), "message sans historique");
        assert!(forget_message(&app, 2).unwrap());
        assert!(app.store.history(2).unwrap().is_empty());
        assert_eq!(app.store.logged(Some(10), 100).unwrap().len(), 1);
        assert_eq!(run(&app, 10, "!cinder clear").unwrap().contains("1 message"), true);
        assert!(app.store.logged(None, 100).unwrap().is_empty());
    }
}
