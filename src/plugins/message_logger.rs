//! Message logger : garde les anciennes versions des messages modifiés et les
//! messages supprimés.
//!
//! - `MESSAGE_UPDATE` : le contenu affiché devient « nouveau contenu » suivi des
//!   anciennes versions en petit texte (`-# ✏️ avant : …`).
//! - `MESSAGE_DELETE` : l'événement n'est pas transmis à Phoenix. À la place, il
//!   reçoit une mise à jour du message avec la mention `-# 🗑️ message supprimé`.
//! - Historique (`GET /channels/{id}/messages`) : les messages supprimés sont
//!   réinsérés et les messages modifiés décorés, donc ça tient après un redémarrage.

use std::sync::{Arc, LazyLock};

use anyhow::Result;
use regex::{Captures, Regex};
use serde_json::Value;
use tracing::{debug, info};

use crate::cdn_cache;
use crate::plugins::presence;
use crate::config::{DeletedStyle, MessageLoggerConfig};
use crate::state::App;
use crate::store::{Observed, Stored};
use crate::util::{one_line, query_params, snowflake};

/// Faut-il enregistrer ce message ? (`msg` doit contenir l'auteur.)
pub fn should_log(app: &App, msg: &Value) -> bool {
    let cfg = &app.cfg.message_logger;
    if !cfg.enabled {
        return false;
    }
    let author = &msg["author"];
    if cfg.ignore_self {
        if let (Some(author_id), Some(me)) = (snowflake(&author["id"]), app.self_id()) {
            if author_id == me {
                return false;
            }
        }
    }
    if cfg.ignore_bots && author["bot"].as_bool() == Some(true) {
        return false;
    }
    // Messages éphémères (réponses de commandes « seul toi peux voir ceci »).
    if msg["flags"].as_u64().is_some_and(|f| f & 64 != 0) {
        return false;
    }
    let channel = snowflake(&msg["channel_id"]);
    if channel.is_some_and(|c| cfg.is_channel_ignored(c)) {
        return false;
    }
    match snowflake(&msg["guild_id"]) {
        Some(guild) => cfg.log_guilds && !cfg.is_guild_ignored(guild),
        None => cfg.log_guilds || channel.is_some_and(|c| app.is_private_channel(c)),
    }
}

pub fn on_create(app: &Arc<App>, d: &Value) -> Result<()> {
    if !should_log(app, d) {
        return Ok(());
    }
    app.store.observe(d)?;

    let cfg = &app.cfg.attachments;
    let in_guild = d.get("guild_id").is_some_and(|g| !g.is_null());
    if (in_guild && cfg.prefetch_guilds) || (!in_guild && cfg.prefetch_dms) {
        if let Some(list) = d["attachments"].as_array() {
            for a in list {
                if let Some(url) = a["url"].as_str() {
                    cdn_cache::prefetch(app, url, a["size"].as_u64());
                }
            }
        }
    }
    Ok(())
}

/// Renvoie `true` si le contenu de l'événement a été modifié.
pub fn on_update(app: &Arc<App>, d: &mut Value) -> Result<bool> {
    let cfg = &app.cfg.message_logger;
    let Some(id) = snowflake(&d["id"]) else { return Ok(false) };

    // Une mise à jour partielle n'a pas d'auteur : on filtre avec la version stockée.
    let allowed = if d.get("author").is_some() {
        should_log(app, d)
    } else {
        match app.store.get(id)? {
            Some(stored) => should_log(app, &stored.json),
            None => false,
        }
    };
    if !allowed {
        return Ok(false);
    }

    if let Observed::Edited { .. } = app.store.observe(d)? {
        info!("✏️  message modifié enregistré (salon {})", channel_of(d));
    }
    if !cfg.log_edits {
        return Ok(false);
    }
    let Some(content) = d.get("content").and_then(Value::as_str) else { return Ok(false) };
    let history = app.store.history(id)?;
    if history.is_empty() {
        return Ok(false);
    }
    let decorated = decorate(content, &history, false, cfg, d);
    d["content"] = Value::String(decorated);
    Ok(true)
}

/// Renvoie le message à réafficher (décoré « supprimé ») si on le connaissait.
pub fn on_delete(app: &Arc<App>, d: &Value) -> Result<Option<Value>> {
    let Some(id) = snowflake(&d["id"]) else { return Ok(None) };
    let msg = keep_deleted(app, id, d)?;
    if msg.is_some() {
        info!("🗑️  message supprimé conservé (salon {})", channel_of(d));
    }
    Ok(msg)
}

/// Renvoie (messages conservés, ids à laisser supprimer normalement).
pub fn on_delete_bulk(app: &Arc<App>, d: &Value) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut kept = Vec::new();
    let mut remaining = Vec::new();
    for raw_id in d["ids"].as_array().cloned().unwrap_or_default() {
        match snowflake(&raw_id) {
            Some(id) => match keep_deleted(app, id, d)? {
                Some(msg) => kept.push(msg),
                None => remaining.push(raw_id),
            },
            None => remaining.push(raw_id),
        }
    }
    if !kept.is_empty() {
        info!("🗑️  {} message(s) supprimé(s) en masse conservé(s) (salon {})", kept.len(), channel_of(d));
    }
    Ok((kept, remaining))
}

fn keep_deleted(app: &App, id: u64, event: &Value) -> Result<Option<Value>> {
    let cfg = &app.cfg.message_logger;
    if !cfg.enabled || !cfg.log_deletes {
        return Ok(None);
    }
    let Some(stored) = app.store.get(id)? else { return Ok(None) };
    if !stored.json.is_object() || !should_log(app, &stored.json) {
        return Ok(None);
    }
    let stored = app.store.mark_deleted(id)?.unwrap_or(stored);
    let history = if cfg.log_edits { app.store.history(id)? } else { Vec::new() };

    let mut msg = deleted_view(&stored, &history, cfg);
    if msg.get("channel_id").is_none() {
        msg["channel_id"] = Value::String(stored.channel_id.to_string());
    }
    if let Some(guild) = event.get("guild_id").filter(|g| !g.is_null()) {
        msg["guild_id"] = guild.clone();
    }
    Ok(Some(msg))
}

/// Message supprimé tel qu'on le réaffiche dans Phoenix.
fn deleted_view(stored: &Stored, history: &[String], cfg: &MessageLoggerConfig) -> Value {
    let mut msg = stored.json.clone();
    msg["content"] = Value::String(decorate(&stored.content, history, true, cfg, &stored.json));
    if cfg.deleted_style != DeletedStyle::Subtext {
        // Les anciennes versions sont déjà dans le bloc : pas besoin de « (edited) ».
        msg["edited_timestamp"] = Value::Null;
    }
    msg
}

fn channel_of(d: &Value) -> String {
    d["channel_id"].as_str().unwrap_or("?").to_string()
}

const ANSI_RED: &str = "\u{1b}[31m";
const ANSI_GREY: &str = "\u{1b}[30m";

/// Texte lisible dans un bloc de code : mentions et émojis personnalisés
/// remplacés par leur nom (sinon `<@123…>` s'afficherait tel quel).
fn plain(text: &str, msg: &Value) -> String {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<(@!?|@&|#|a?:\w+:)(\d+)>").unwrap());
    let replaced = TOKENS.replace_all(text, |c: &Captures| {
        let (kind, id) = (&c[1], &c[2]);
        match kind {
            "@" | "@!" => {
                let name = msg["mentions"].as_array().and_then(|users| {
                    users.iter().find(|u| u["id"].as_str() == Some(id)).and_then(|u| {
                        u["global_name"].as_str().or_else(|| u["username"].as_str()).map(str::to_string)
                    })
                });
                format!("@{}", name.unwrap_or_else(|| "utilisateur".to_string()))
            }
            "@&" => "@rôle".to_string(),
            "#" => "#salon".to_string(),
            emoji => emoji.trim_start_matches('a').to_string(),
        }
    });
    replaced.replace("```", "ˋˋˋ")
}

/// Contenu affiché dans Phoenix pour un message modifié et/ou supprimé.
///
/// - Modifié : les anciennes versions en petit texte gris au-dessus, puis le
///   message actuel tel quel.
/// - Supprimé (style `ansi`, par défaut) : tout le message en rouge, anciennes
///   versions comprises, comme le MessageLogger de Vencord.
pub fn decorate(content: &str, history: &[String], deleted: bool, cfg: &MessageLoggerConfig, msg: &Value) -> String {
    let start = if cfg.max_history == 0 { history.len() } else { history.len().saturating_sub(cfg.max_history) };
    let shown = &history[start..];

    if deleted && cfg.deleted_style != DeletedStyle::Subtext {
        // Anciennes versions en gris, contenu supprimé en rouge.
        let (fence, old_prefix, prefix) = match cfg.deleted_style {
            DeletedStyle::Diff => ("```diff\n", "  ", "- "),
            _ => ("```ansi\n", ANSI_GREY, ANSI_RED),
        };
        let mut block = String::from(fence);
        let mut push = |text: &str, prefix: &str| {
            for line in text.lines() {
                block.push_str(prefix);
                block.push_str(line);
                block.push('\n');
            }
        };
        if start > 0 {
            push(&format!("… {start} version(s) plus ancienne(s)"), old_prefix);
        }
        for old in shown {
            push(&plain(old, msg), old_prefix);
        }
        if content.trim().is_empty() {
            push("🗑️ pièce jointe supprimée", prefix);
        } else {
            push(&plain(content, msg), prefix);
        }
        block.push_str("```");
        return block;
    }

    let mut lines: Vec<String> = Vec::new();
    if start > 0 {
        lines.push(format!("-# … {start} version(s) plus ancienne(s)"));
    }
    for old in shown {
        lines.push(format!("-# {}", one_line(old, 300)));
    }
    if !content.is_empty() {
        lines.push(content.to_string());
    }
    if deleted {
        lines.push("-# 🗑️ message supprimé".to_string());
    }
    lines.join("\n")
}

/// Réponse de `GET /channels/{id}/messages` : enregistre les messages, décore
/// ceux qui ont été modifiés et réinsère ceux qui ont été supprimés.
pub fn patch_message_list(app: &App, channel_id: u64, query: Option<&str>, body: &[u8]) -> Result<Option<Vec<u8>>> {
    let cfg = &app.cfg.message_logger;
    if !cfg.enabled {
        return Ok(None);
    }
    let mut msgs: Vec<Value> = serde_json::from_slice(body)?;
    let mut changed = false;

    for m in msgs.iter_mut() {
        if !should_log(app, m) {
            continue;
        }
        let Some(id) = snowflake(&m["id"]) else { continue };
        if let Observed::Edited { .. } = app.store.observe(m)? {
            debug!("modification faite pendant que Phoenix était fermé (message {id})");
        }
        if !cfg.log_edits {
            continue;
        }
        let history = app.store.history(id)?;
        if history.is_empty() {
            continue;
        }
        if let Some(content) = m.get("content").and_then(Value::as_str) {
            let decorated = decorate(content, &history, false, cfg, m);
            m["content"] = Value::String(decorated);
            changed = true;
        }
    }

    if cfg.log_deletes && !cfg.is_channel_ignored(channel_id) {
        let params = query_params(query);
        let paging = ["before", "after", "around"].iter().any(|k| params.contains_key(*k));
        let ids: Vec<u64> = msgs.iter().filter_map(|m| snowflake(&m["id"])).collect();
        let range = match (ids.iter().min(), ids.iter().max()) {
            // Page la plus récente : on inclut aussi les supprimés plus récents que la page.
            (Some(&lo), Some(&hi)) => Some((Some(lo), if paging { Some(hi) } else { None })),
            _ if !paging => Some((None, None)),
            _ => None,
        };
        if let Some((lo, hi)) = range {
            let limit = params
                .get("limit")
                .and_then(|l| l.parse::<usize>().ok())
                .unwrap_or(50)
                .clamp(1, 100);
            let mut inserted = 0;
            for stored in app.store.deleted_in_range(channel_id, lo, hi, limit)? {
                if ids.contains(&stored.id) || !stored.json.is_object() || !should_log(app, &stored.json) {
                    continue;
                }
                let history = if cfg.log_edits { app.store.history(stored.id)? } else { Vec::new() };
                msgs.push(deleted_view(&stored, &history, cfg));
                inserted += 1;
            }
            if inserted > 0 {
                debug!("{inserted} message(s) supprimé(s) réinséré(s) dans l'historique du salon {channel_id}");
                msgs.sort_by_key(|m| std::cmp::Reverse(snowflake(&m["id"]).unwrap_or(0)));
                changed = true;
            }
        }
    }

    // Icônes d'appareil après le nom des auteurs (après l'enregistrement, qui reste propre).
    for m in msgs.iter_mut() {
        changed |= presence::decorate_message_author(app, m);
    }

    Ok(if changed { Some(serde_json::to_vec(&msgs)?) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(id: &str, content: &str) -> Value {
        json!({
            "id": id, "channel_id": "10", "content": content, "type": 0,
            "author": {"id": "5", "username": "bob"}, "attachments": [], "embeds": []
        })
    }

    #[test]
    fn decorate_formats() {
        let cfg = MessageLoggerConfig::default();
        let m = json!({});
        assert_eq!(decorate("salut", &[], false, &cfg, &m), "salut");
        // Modifié : anciennes versions en petit texte au-dessus.
        assert_eq!(
            decorate("v3", &["v1".into(), "v2\nligne".into()], false, &cfg, &m),
            "-# v1\n-# v2 ↵ ligne\nv3"
        );
        // Supprimé : tout en rouge.
        assert_eq!(
            decorate("a\nb", &["v0".into()], true, &cfg, &m),
            "```ansi\n\u{1b}[30mv0\n\u{1b}[31ma\n\u{1b}[31mb\n```"
        );
        assert_eq!(decorate("", &[], true, &cfg, &m), "```ansi\n\u{1b}[31m🗑️ pièce jointe supprimée\n```");

        let mut diff = cfg.clone();
        diff.deleted_style = DeletedStyle::Diff;
        assert_eq!(decorate("a", &[], true, &diff, &m), "```diff\n- a\n```");
        let mut sub = cfg.clone();
        sub.deleted_style = DeletedStyle::Subtext;
        assert_eq!(decorate("a", &["z".into()], true, &sub, &m), "-# z\na\n-# 🗑️ message supprimé");

        let many: Vec<String> = (0..8).map(|i| format!("v{i}")).collect();
        let out = decorate("x", &many, false, &cfg, &m);
        assert!(out.starts_with("-# … 3 version(s) plus ancienne(s)"));
        assert!(!out.contains("-# v2\n"));
        assert!(out.ends_with("-# v7\nx"));
    }

    #[test]
    fn code_blocks_resolve_mentions_and_emojis() {
        let cfg = MessageLoggerConfig::default();
        let m = json!({"mentions": [{"id": "42", "username": "alice", "global_name": "Alice"}]});
        let out = decorate("yo <@42> <@!7> <#9> <:pog:123> ```x```", &[], true, &cfg, &m);
        assert!(out.contains("yo @Alice @utilisateur #salon :pog: ˋˋˋxˋˋˋ"), "{out}");
    }

    #[test]
    fn gateway_edit_then_delete() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(1);

        on_create(&app, &msg("100", "salut")).unwrap();
        let mut upd = msg("100", "salut !");
        assert!(on_update(&app, &mut upd).unwrap());
        assert_eq!(upd["content"], "-# salut\nsalut !");

        let kept = on_delete(&app, &json!({"id": "100", "channel_id": "10"})).unwrap().unwrap();
        assert_eq!(kept["content"], "```ansi\n\u{1b}[30msalut\n\u{1b}[31msalut !\n```");
        assert!(kept["edited_timestamp"].is_null());
        assert_eq!(kept["author"]["username"], "bob");

        // Inconnu : la suppression passe normalement.
        assert!(on_delete(&app, &json!({"id": "999", "channel_id": "10"})).unwrap().is_none());
    }

    #[test]
    fn own_messages_are_not_logged() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(5);
        on_create(&app, &msg("100", "à moi")).unwrap();
        assert!(on_delete(&app, &json!({"id": "100", "channel_id": "10"})).unwrap().is_none());
    }

    #[test]
    fn history_reinserts_deleted_messages() {
        let app = App::for_tests();
        for (id, c) in [("100", "a"), ("200", "b"), ("300", "c"), ("400", "d")] {
            on_create(&app, &msg(id, c)).unwrap();
        }
        on_delete(&app, &json!({"id": "200", "channel_id": "10"})).unwrap();
        on_delete(&app, &json!({"id": "400", "channel_id": "10"})).unwrap();

        // Page la plus récente renvoyée par Discord (sans les supprimés).
        let page = serde_json::to_vec(&vec![msg("300", "c"), msg("100", "a")]).unwrap();
        let out = patch_message_list(&app, 10, Some("limit=50"), &page).unwrap().unwrap();
        let out: Vec<Value> = serde_json::from_slice(&out).unwrap();
        let ids: Vec<&str> = out.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["400", "300", "200", "100"]);
        assert_eq!(out[0]["content"], "```ansi\n\u{1b}[31md\n```");

        // Page plus ancienne : seuls les supprimés dans l'intervalle.
        let page = serde_json::to_vec(&vec![msg("100", "a")]).unwrap();
        assert!(patch_message_list(&app, 10, Some("before=150&limit=50"), &page).unwrap().is_none());
    }

    #[test]
    fn history_detects_offline_edits() {
        let app = App::for_tests();
        on_create(&app, &msg("100", "avant")).unwrap();
        let page = serde_json::to_vec(&vec![msg("100", "après")]).unwrap();
        let out = patch_message_list(&app, 10, None, &page).unwrap().unwrap();
        let out: Vec<Value> = serde_json::from_slice(&out).unwrap();
        assert_eq!(out[0]["content"], "-# avant\naprès");
    }
}
