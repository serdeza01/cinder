//! Message logger: keeps previous versions of edited messages and keeps
//! deleted messages visible.
//!
//! - `MESSAGE_UPDATE`: previous versions are shown above the message, in small
//!   grey text.
//! - `MESSAGE_DELETE`: the event is not forwarded to Phoenix. It gets a message
//!   update instead, showing the message as deleted (red text by default).
//! - History (`GET /channels/{id}/messages`): deleted messages are inserted
//!   back and edited ones decorated, so everything survives a restart.

use std::sync::{Arc, LazyLock};

use anyhow::Result;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use tracing::{debug, info};

use crate::cdn_cache;
use crate::config::{DeletedStyle, MessageLoggerConfig};
use crate::plugins::presence;
use crate::state::App;
use crate::store::{Observed, Stored};
use crate::util::{one_line, query_params, snowflake};

/// Discord's red, used for the bar of deleted messages.
const DELETED_COLOR: u32 = 0xF23F43;
const ANSI_RED: &str = "\u{1b}[31m";
const ANSI_GREY: &str = "\u{1b}[30m";

/// Should this message be logged? (`msg` must contain the author.)
pub fn should_log(app: &App, msg: &Value) -> bool {
    let cfg = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]));
    let cfg = &cfg.message_logger;
    if !cfg.enabled {
        return false;
    }
    let author = &msg["author"];
    if !cfg.log_own {
        if let (Some(author_id), Some(me)) = (snowflake(&author["id"]), app.self_id()) {
            if author_id == me {
                return false;
            }
        }
    }
    if cfg.ignore_bots && author["bot"].as_bool() == Some(true) {
        return false;
    }
    // Ephemeral messages ("only you can see this").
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
    app.health.acted("logger");

    let cfg = app.cfg();
    let in_guild = d.get("guild_id").is_some_and(|g| !g.is_null());
    if (in_guild && cfg.attachments.prefetch_guilds) || (!in_guild && cfg.attachments.prefetch_dms) {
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

/// Returns `true` if the event content was changed.
pub fn on_update(app: &Arc<App>, d: &mut Value) -> Result<bool> {
    let cfg = app.cfg();
    let cfg = &cfg.message_logger;
    let Some(id) = snowflake(&d["id"]) else { return Ok(false) };

    // A partial update has no author: filter with the stored version.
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
        info!("✏️  edited message logged (channel {})", channel_of(d));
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
    app.health.acted("logger");
    Ok(true)
}

/// Returns the message to show again (as deleted) if it was known.
pub fn on_delete(app: &Arc<App>, d: &Value) -> Result<Option<Value>> {
    let Some(id) = snowflake(&d["id"]) else { return Ok(None) };
    let msg = keep_deleted(app, id, d, true)?;
    if msg.is_some() {
        info!("🗑️  deleted message kept (channel {})", channel_of(d));
    }
    Ok(msg)
}

/// Returns (kept messages, ids to delete normally).
pub fn on_delete_bulk(app: &Arc<App>, d: &Value) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut kept = Vec::new();
    let mut remaining = Vec::new();
    for raw_id in d["ids"].as_array().cloned().unwrap_or_default() {
        match snowflake(&raw_id) {
            Some(id) => match keep_deleted(app, id, d, true)? {
                Some(msg) => kept.push(msg),
                None => remaining.push(raw_id),
            },
            None => remaining.push(raw_id),
        }
    }
    if !kept.is_empty() {
        info!("🗑️  {} bulk-deleted message(s) kept (channel {})", kept.len(), channel_of(d));
    }
    Ok((kept, remaining))
}

/// `alert`: a ghost ping may send a notification.
fn keep_deleted(app: &App, id: u64, event: &Value, alert: bool) -> Result<Option<Value>> {
    let cfg = app.cfg();
    let cfg = &cfg.message_logger;
    if !cfg.enabled || !cfg.log_deletes {
        return Ok(None);
    }
    let Some(stored) = app.store.get(id)? else { return Ok(None) };
    if !stored.json.is_object() || !should_log(app, &stored.json) {
        return Ok(None);
    }
    let stored = app.store.mark_deleted(id)?.unwrap_or(stored);
    let history = if cfg.log_edits { app.store.history(id)? } else { Vec::new() };

    let ghost = cfg.flag_ghost_pings && pings(&stored.json, app.self_id());
    if ghost {
        info!("👻 ghost ping kept (channel {})", stored.channel_id);
        let here =
            crate::settings::scopes::config_here(app, Some(stored.channel_id), snowflake(&stored.json["guild_id"]));
        if alert && here.mods.ghost_ping_alerts {
            let author = &stored.json["author"];
            let who = author["global_name"].as_str().or_else(|| author["username"].as_str()).unwrap_or("Someone");
            app.notify(
                "👻 Ghost ping",
                &format!("{who} mentioned you, then deleted the message. It stays visible in red."),
            );
            app.health.acted("ghost-alerts");
        }
    }
    let mut msg = deleted_view(&stored, &history, cfg, ghost);
    if msg.get("channel_id").is_none() {
        msg["channel_id"] = Value::String(stored.channel_id.to_string());
    }
    if let Some(guild) = event.get("guild_id").filter(|g| !g.is_null()) {
        msg["guild_id"] = guild.clone();
    }
    app.health.acted("logger");
    Ok(Some(msg))
}

/// One of your own messages that you just deleted from Phoenix, as it should
/// be shown again (or `None` if it is not kept). The gateway's deletion may
/// have come first and marked it already.
///
/// Phoenix may take the message off the screen by itself as soon as Discord
/// confirms the deletion, without waiting for the gateway's deletion (which
/// cinder turns into an update, too late then). The caller puts it back.
pub fn deleted_by_you(app: &App, id: u64) -> Result<Option<Value>> {
    let Some(me) = app.self_id() else { return Ok(None) };
    let Some(stored) = app.store.get(id)? else { return Ok(None) };
    if snowflake(&stored.json["author"]["id"]) != Some(me) {
        return Ok(None);
    }
    let mut msg = keep_deleted(app, id, &Value::Null, false)?;
    if let Some(obj) = msg.as_mut().and_then(Value::as_object_mut) {
        // Not tied to a message being sent.
        obj.remove("nonce");
    }
    Ok(msg)
}

/// The previous versions shown above an edited message are part of its text
/// in Phoenix: editing that message again would send them to Discord. They
/// are taken out of the edit (`PATCH` body) before it leaves.
pub fn clean_edit(app: &App, message_id: u64, body: &[u8]) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let content = v.get("content")?.as_str()?;
    let history = app.store.history(message_id).ok()?;
    let cleaned = strip_versions(content, &history)?;
    v.as_object_mut()?.insert("content".into(), Value::String(cleaned));
    debug!("previous versions taken out of an edit");
    serde_json::to_vec(&v).ok()
}

/// `content` without the `-# …` lines of previous versions at its start, or
/// `None` if it does not start with any.
fn strip_versions(content: &str, history: &[String]) -> Option<String> {
    let shown: Vec<String> = history.iter().map(|old| format!("-# {}", one_line(old, 300))).collect();
    let is_version = |line: &str| {
        let line = line.trim_end_matches('\r');
        let older = line.strip_prefix("-# … ").is_some_and(|l| l.ends_with(" older version(s)"));
        older || shown.iter().any(|s| s == line)
    };
    let mut rest = content;
    let mut stripped = false;
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        if !is_version(line) {
            break;
        }
        stripped = true;
        rest = after;
    }
    stripped.then(|| rest.to_string())
}

/// Discord's answer to an edit you made: Phoenix may show it in place of the
/// gateway's update, so it gets the previous versions too.
pub fn patch_edit_response(app: &App, body: &[u8]) -> Option<Vec<u8>> {
    let mut msg: Value = serde_json::from_slice(body).ok()?;
    let id = snowflake(&msg["id"])?;
    let cfg = app.cfg();
    if !cfg.message_logger.log_edits || !should_log(app, &msg) {
        return None;
    }
    app.store.observe(&msg).ok()?;
    let history = app.store.history(id).ok()?;
    if history.is_empty() {
        return None;
    }
    let content = msg.get("content")?.as_str()?.to_string();
    let decorated = decorate(&content, &history, false, &cfg.message_logger, &msg);
    msg.as_object_mut()?.insert("content".into(), Value::String(decorated));
    app.health.acted("logger");
    serde_json::to_vec(&msg).ok()
}

/// Did this message mention you? Once deleted, it is a "ghost ping".
pub fn pings(msg: &Value, me: Option<u64>) -> bool {
    let Some(me) = me else { return false };
    if snowflake(&msg["author"]["id"]) == Some(me) {
        return false;
    }
    msg["mention_everyone"].as_bool() == Some(true)
        || msg["mentions"].as_array().is_some_and(|list| list.iter().any(|u| snowflake(&u["id"]) == Some(me)))
}

const GHOST_PING: &str = "👻 ghost ping: you were mentioned";

/// A deleted message as shown again in Phoenix.
pub fn deleted_view(stored: &Stored, history: &[String], cfg: &MessageLoggerConfig, ghost: bool) -> Value {
    let mut msg = stored.json.clone();
    if cfg.deleted_style == DeletedStyle::Embed {
        // Text in a card with a red bar, no code block (nothing to copy).
        let mut desc = previous_versions(history, cfg);
        if !stored.content.trim().is_empty() {
            if !desc.is_empty() {
                desc.push('\n');
            }
            desc.push_str(&stored.content);
        }
        let mut card = json!({
            "type": "rich",
            "color": DELETED_COLOR,
            "footer": { "text": if ghost { format!("Deleted message · {GHOST_PING}") } else { "Deleted message".into() } },
        });
        if !desc.is_empty() {
            card["description"] = Value::String(desc);
        }
        let mut embeds = vec![card];
        if let Some(existing) = stored.json["embeds"].as_array() {
            embeds.extend(existing.iter().cloned());
        }
        msg["embeds"] = Value::Array(embeds);
        msg["content"] = Value::String(String::new());
    } else {
        let mut content = decorate(&stored.content, history, true, cfg, &stored.json);
        if ghost {
            content.push_str("\n-# ");
            content.push_str(GHOST_PING);
        }
        msg["content"] = Value::String(content);
    }
    if cfg.deleted_style != DeletedStyle::Subtext {
        // Previous versions are already shown: no "(edited)" label.
        msg["edited_timestamp"] = Value::Null;
    }
    if cfg.tint_deleted_attachments {
        if let Some(list) = msg.get_mut("attachments").and_then(Value::as_array_mut) {
            for a in list {
                for field in ["url", "proxy_url"] {
                    if let Some(u) = a[field].as_str() {
                        a[field] = Value::String(cdn_cache::mark_deleted_url(u));
                    }
                }
            }
        }
    }
    msg
}

fn channel_of(d: &Value) -> String {
    d["channel_id"].as_str().unwrap_or("?").to_string()
}

/// Readable text for a code block: mentions and custom emojis replaced by
/// their name (otherwise `<@123…>` would show as is).
fn plain(text: &str, msg: &Value) -> String {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<(@!?|@&|#|a?:\w+:)(\d+)>").unwrap());
    let replaced = TOKENS.replace_all(text, |c: &Captures| {
        let (kind, id) = (&c[1], &c[2]);
        match kind {
            "@" | "@!" => {
                let name = msg["mentions"].as_array().and_then(|users| {
                    users
                        .iter()
                        .find(|u| u["id"].as_str() == Some(id))
                        .and_then(|u| u["global_name"].as_str().or_else(|| u["username"].as_str()).map(str::to_string))
                });
                format!("@{}", name.unwrap_or_else(|| "user".to_string()))
            }
            "@&" => "@role".to_string(),
            "#" => "#channel".to_string(),
            emoji => emoji.trim_start_matches('a').to_string(),
        }
    });
    replaced.replace("```", "ˋˋˋ")
}

/// Previous versions as small grey lines (`-# …`), oldest first.
fn previous_versions(history: &[String], cfg: &MessageLoggerConfig) -> String {
    let start = if cfg.max_history == 0 { history.len() } else { history.len().saturating_sub(cfg.max_history) };
    let mut lines: Vec<String> = Vec::new();
    if start > 0 {
        lines.push(format!("-# … {start} older version(s)"));
    }
    for old in &history[start..] {
        lines.push(format!("-# {}", one_line(old, 300)));
    }
    lines.join("\n")
}

/// Content shown in Phoenix for an edited and/or deleted message (all styles
/// but `embed`, which is built in [`deleted_view`]).
pub fn decorate(content: &str, history: &[String], deleted: bool, cfg: &MessageLoggerConfig, msg: &Value) -> String {
    let start = if cfg.max_history == 0 { history.len() } else { history.len().saturating_sub(cfg.max_history) };
    let shown = &history[start..];

    if deleted && matches!(cfg.deleted_style, DeletedStyle::Ansi | DeletedStyle::Diff) {
        // Previous versions in grey, deleted content in red.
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
            push(&format!("… {start} older version(s)"), old_prefix);
        }
        for old in shown {
            push(&plain(old, msg), old_prefix);
        }
        if content.trim().is_empty() {
            push("🗑️ attachment deleted", prefix);
        } else {
            push(&plain(content, msg), prefix);
        }
        block.push_str("```");
        return block;
    }

    let mut lines: Vec<String> = Vec::new();
    let versions = previous_versions(history, cfg);
    if !versions.is_empty() {
        lines.push(versions);
    }
    if !content.is_empty() {
        lines.push(content.to_string());
    }
    if deleted {
        lines.push("-# 🗑️ deleted".to_string());
    }
    lines.join("\n")
}

/// `GET /channels/{id}/messages` response: logs the messages, decorates the
/// edited ones and inserts the deleted ones back.
pub fn patch_message_list(app: &App, channel_id: u64, query: Option<&str>, body: &[u8]) -> Result<Option<Vec<u8>>> {
    let cfg = crate::settings::scopes::config_here(app, Some(channel_id), None);
    let cfg = &cfg.message_logger;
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
            debug!("edit made while Phoenix was closed (message {id})");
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
            // Latest page: also include deleted messages newer than the page.
            (Some(&lo), Some(&hi)) => Some((Some(lo), if paging { Some(hi) } else { None })),
            _ if !paging => Some((None, None)),
            _ => None,
        };
        if let Some((lo, hi)) = range {
            let limit = params.get("limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(50).clamp(1, 100);
            let mut inserted = 0;
            for stored in app.store.deleted_in_range(channel_id, lo, hi, limit)? {
                if ids.contains(&stored.id) || !stored.json.is_object() || !should_log(app, &stored.json) {
                    continue;
                }
                let history = if cfg.log_edits { app.store.history(stored.id)? } else { Vec::new() };
                let ghost = cfg.flag_ghost_pings && pings(&stored.json, app.self_id());
                msgs.push(deleted_view(&stored, &history, cfg, ghost));
                inserted += 1;
            }
            if inserted > 0 {
                debug!("{inserted} deleted message(s) inserted back in channel {channel_id}");
                msgs.sort_by_key(|m| std::cmp::Reverse(snowflake(&m["id"]).unwrap_or(0)));
                changed = true;
            }
        }
    }

    if changed {
        app.health.acted("logger");
    }
    // Device icons after the authors' names (after logging, which stays clean).
    for m in msgs.iter_mut() {
        changed |= presence::decorate_message_author(app, m);
    }

    Ok(if changed { Some(serde_json::to_vec(&msgs)?) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, content: &str) -> Value {
        json!({
            "id": id, "channel_id": "10", "content": content, "type": 0,
            "author": {"id": "5", "username": "bob"},
            "attachments": [{"id": "77", "url": "https://cdn.discordapp.com/attachments/10/77/a.png?ex=1", "proxy_url": "https://media.discordapp.net/attachments/10/77/a.png?ex=1"}],
            "embeds": []
        })
    }

    #[test]
    fn detects_ghost_pings() {
        let mut m = msg("1", "hey <@7>");
        assert!(!pings(&m, Some(7)), "no mention data");
        m["mentions"] = json!([{ "id": "7" }]);
        assert!(pings(&m, Some(7)));
        assert!(!pings(&m, Some(8)));
        assert!(!pings(&m, None));
        let mut everyone = msg("2", "@everyone");
        everyone["mention_everyone"] = json!(true);
        assert!(pings(&everyone, Some(7)));
        // Your own message is not a ghost ping.
        assert!(!pings(&everyone, Some(5)));
    }

    #[test]
    fn marks_ghost_pings_in_every_style() {
        let stored = Stored { id: 1, channel_id: 10, content: "hey".into(), json: msg("1", "hey"), deleted: true };
        let mut cfg = MessageLoggerConfig::default();
        for style in [DeletedStyle::Ansi, DeletedStyle::Diff, DeletedStyle::Subtext] {
            cfg.deleted_style = style;
            let view = deleted_view(&stored, &[], &cfg, true);
            assert!(view["content"].as_str().unwrap().ends_with(GHOST_PING), "{style:?}");
            let view = deleted_view(&stored, &[], &cfg, false);
            assert!(!view["content"].as_str().unwrap().contains("ghost"), "{style:?}");
        }
        cfg.deleted_style = DeletedStyle::Embed;
        let view = deleted_view(&stored, &[], &cfg, true);
        assert!(view["embeds"][0]["footer"]["text"].as_str().unwrap().contains("ghost ping"));
    }

    #[test]
    fn decorate_formats() {
        let cfg = MessageLoggerConfig::default();
        let m = json!({});
        assert_eq!(decorate("hello", &[], false, &cfg, &m), "hello");
        // Edited: previous versions in small text above.
        assert_eq!(decorate("v3", &["v1".into(), "v2\nline".into()], false, &cfg, &m), "-# v1\n-# v2 ↵ line\nv3");

        let mut ansi = cfg.clone();
        ansi.deleted_style = DeletedStyle::Ansi;
        assert_eq!(
            decorate("a\nb", &["v0".into()], true, &ansi, &m),
            "```ansi\n\u{1b}[30mv0\n\u{1b}[31ma\n\u{1b}[31mb\n```"
        );
        let mut diff = cfg.clone();
        diff.deleted_style = DeletedStyle::Diff;
        assert_eq!(decorate("a", &[], true, &diff, &m), "```diff\n- a\n```");
        let mut sub = cfg.clone();
        sub.deleted_style = DeletedStyle::Subtext;
        assert_eq!(decorate("a", &["z".into()], true, &sub, &m), "-# z\na\n-# 🗑️ deleted");

        let many: Vec<String> = (0..8).map(|i| format!("v{i}")).collect();
        let out = decorate("x", &many, false, &cfg, &m);
        assert!(out.starts_with("-# … 3 older version(s)"));
        assert!(!out.contains("-# v2\n"));
        assert!(out.ends_with("-# v7\nx"));
    }

    #[test]
    fn code_blocks_resolve_mentions_and_emojis() {
        let cfg = MessageLoggerConfig { deleted_style: DeletedStyle::Ansi, ..Default::default() };
        let m = json!({"mentions": [{"id": "42", "username": "alice", "global_name": "Alice"}]});
        let out = decorate("yo <@42> <@!7> <#9> <:pog:123> ```x```", &[], true, &cfg, &m);
        assert!(out.contains("yo @Alice @user #channel :pog: ˋˋˋxˋˋˋ"), "{out}");
    }

    #[test]
    fn deleted_messages_are_red_by_default() {
        let app = App::for_tests();
        on_create(&app, &msg("100", "hello")).unwrap();
        let mut upd = msg("100", "hello!");
        on_update(&app, &mut upd).unwrap();

        let kept = on_delete(&app, &json!({"id": "100", "channel_id": "10"})).unwrap().unwrap();
        assert_eq!(kept["content"], "```ansi\n\u{1b}[30mhello\n\u{1b}[31mhello!\n```");
        assert!(kept["embeds"].as_array().unwrap().is_empty());
        assert!(kept["edited_timestamp"].is_null());
        assert!(kept["attachments"][0]["url"].as_str().unwrap().ends_with("&cinder=deleted"));
    }

    #[test]
    fn embed_style_shows_red_cards() {
        let app = App::for_tests();
        app.update_cfg(|c| c.message_logger.deleted_style = DeletedStyle::Embed);
        app.session.lock().unwrap().self_id = Some(1);

        on_create(&app, &msg("100", "hello")).unwrap();
        let mut upd = msg("100", "hello!");
        assert!(on_update(&app, &mut upd).unwrap());
        assert_eq!(upd["content"], "-# hello\nhello!");

        let kept = on_delete(&app, &json!({"id": "100", "channel_id": "10"})).unwrap().unwrap();
        assert_eq!(kept["content"], "");
        assert_eq!(kept["embeds"][0]["color"], DELETED_COLOR);
        assert_eq!(kept["embeds"][0]["description"], "-# hello\nhello!");
        assert_eq!(kept["embeds"][0]["footer"]["text"], "Deleted message");
        assert!(kept["edited_timestamp"].is_null());
        assert!(kept["attachments"][0]["url"].as_str().unwrap().ends_with("&cinder=deleted"));
        assert!(kept["attachments"][0]["proxy_url"].as_str().unwrap().ends_with("&cinder=deleted"));
        assert_eq!(kept["author"]["username"], "bob");

        // Unknown message: the deletion goes through.
        assert!(on_delete(&app, &json!({"id": "999", "channel_id": "10"})).unwrap().is_none());
    }

    #[test]
    fn own_messages_are_kept_unless_turned_off() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(5);
        on_create(&app, &msg("100", "mine")).unwrap();
        assert!(on_delete(&app, &json!({"id": "100", "channel_id": "10"})).unwrap().is_some());

        app.update_cfg(|c| c.message_logger.log_own = false);
        on_create(&app, &msg("101", "mine too")).unwrap();
        assert!(on_delete(&app, &json!({"id": "101", "channel_id": "10"})).unwrap().is_none());
    }

    #[test]
    fn your_deletion_is_shown_again_without_nonce() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(5);
        let mut mine = msg("100", "oops");
        mine["nonce"] = json!("123");
        on_create(&app, &mine).unwrap();
        on_create(&app, &msg("200", "other")).unwrap();
        // The gateway's deletion may come first: still shown again.
        assert!(on_delete(&app, &json!({"id": "100", "channel_id": "10"})).unwrap().is_some());
        let shown = deleted_by_you(&app, 100).unwrap().unwrap();
        assert!(shown["content"].as_str().unwrap().contains("oops"));
        assert!(shown.get("nonce").is_none());
        assert!(app.store.get(100).unwrap().unwrap().deleted);
        // Not yours, or unknown: nothing.
        app.session.lock().unwrap().self_id = Some(6);
        assert!(deleted_by_you(&app, 200).unwrap().is_none());
        assert!(deleted_by_you(&app, 999).unwrap().is_none());
    }

    #[test]
    fn previous_versions_stay_out_of_edits() {
        let app = App::for_tests();
        on_create(&app, &msg("100", "first")).unwrap();
        let mut edit = msg("100", "second\nline");
        on_update(&app, &mut edit).unwrap();
        let shown = edit["content"].as_str().unwrap().to_string();
        assert_eq!(shown, "-# first\nsecond\nline");

        // Phoenix puts the shown text in the edit box: what leaves is clean.
        let body = json!({ "content": format!("{shown} again") }).to_string();
        let cleaned: Value = serde_json::from_slice(&clean_edit(&app, 100, body.as_bytes()).unwrap()).unwrap();
        assert_eq!(cleaned["content"], "second\nline again");
        // Text that only looks like a version, or a message without history, is untouched.
        assert!(clean_edit(&app, 100, json!({ "content": "-# note\nhi" }).to_string().as_bytes()).is_none());
        assert!(clean_edit(&app, 999, body.as_bytes()).is_none());
        assert!(clean_edit(&app, 100, b"not json").is_none());

        let older = vec!["a".to_string(), "b".to_string()];
        assert_eq!(strip_versions("-# … 3 older version(s)\n-# a\n-# b\nnew", &older).unwrap(), "new");
        assert_eq!(strip_versions("-# a", &older).unwrap(), "");
        assert!(strip_versions("new\n-# a", &older).is_none());
    }

    #[test]
    fn edit_answers_get_previous_versions() {
        let app = App::for_tests();
        on_create(&app, &msg("100", "first")).unwrap();
        // Discord's answer comes before the gateway's update.
        let answer = msg("100", "second").to_string();
        let patched: Value = serde_json::from_slice(&patch_edit_response(&app, answer.as_bytes()).unwrap()).unwrap();
        assert_eq!(patched["content"], "-# first\nsecond");
        // The update that follows adds no second version.
        let mut update = msg("100", "second");
        on_update(&app, &mut update).unwrap();
        assert_eq!(update["content"], "-# first\nsecond");
        assert!(patch_edit_response(&app, msg("300", "never seen").to_string().as_bytes()).is_none());
    }

    #[test]
    fn history_reinserts_deleted_messages() {
        let app = App::for_tests();
        for (id, c) in [("100", "a"), ("200", "b"), ("300", "c"), ("400", "d")] {
            on_create(&app, &msg(id, c)).unwrap();
        }
        on_delete(&app, &json!({"id": "200", "channel_id": "10"})).unwrap();
        on_delete(&app, &json!({"id": "400", "channel_id": "10"})).unwrap();

        // Latest page as returned by Discord (without the deleted ones).
        let page = serde_json::to_vec(&vec![msg("300", "c"), msg("100", "a")]).unwrap();
        let out = patch_message_list(&app, 10, Some("limit=50"), &page).unwrap().unwrap();
        let out: Vec<Value> = serde_json::from_slice(&out).unwrap();
        let ids: Vec<&str> = out.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["400", "300", "200", "100"]);
        assert_eq!(out[0]["content"], "```ansi\n\u{1b}[31md\n```");

        // Older page: only deleted messages inside the range.
        let page = serde_json::to_vec(&vec![msg("100", "a")]).unwrap();
        assert!(patch_message_list(&app, 10, Some("before=150&limit=50"), &page).unwrap().is_none());
    }

    #[test]
    fn history_detects_offline_edits() {
        let app = App::for_tests();
        on_create(&app, &msg("100", "before")).unwrap();
        let page = serde_json::to_vec(&vec![msg("100", "after")]).unwrap();
        let out = patch_message_list(&app, 10, None, &page).unwrap().unwrap();
        let out: Vec<Value> = serde_json::from_slice(&out).unwrap();
        assert_eq!(out[0]["content"], "-# before\nafter");
    }
}
