//! Forgetting the message logger history, and `!cinder` chat commands.
//!
//! Phoenix's right-click menu cannot be extended. Instead:
//! - reacting 🗑️ to a deleted or edited message forgets it (the reaction is
//!   never sent to Discord);
//! - `!cinder clear` forgets the history of the current chat, `!cinder clear all`
//!   the history everywhere. The message is never sent: Phoenix shows cinder's
//!   answer for a few seconds, then it disappears.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde_json::{json, Value};
use tracing::info;

use std::sync::LazyLock;

use regex::Regex;

use crate::plugins::mutual_groups;
use crate::settings::{self, Mod};
use crate::state::App;
use crate::store::Stored;
use crate::update;
use crate::util::snowflake;

static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<@!?(\d+)>").unwrap());

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const PREFIX: &str = "!cinder";
/// How long the answer to a command stays on screen.
const REPLY_TTL: Duration = Duration::from_secs(12);
/// The confirmation of a quick forget only flashes.
const FORGOTTEN_TTL: Duration = Duration::from_secs(3);
/// Longer for lists you may want to click.
const LIST_TTL: Duration = Duration::from_secs(90);

pub const HELP: &str = "\
**cinder** is running. What it does:
• Deleted messages stay visible in red, edited ones show their previous versions in grey.
• 👻 flags deleted messages that mentioned you (ghost pings).
• Reply 🗑️ to a deleted or edited message (or react 🗑️) to forget it.
• `!cinder clear` forgets the history of this chat, `!cinder clear all` the history everywhere.
• Your typing indicator is hidden from others.
• ✍️ shows who is typing in your DM list.
• 💻 📱 🌐 🎮 after a name show which devices someone is using.
• Profiles list the group DMs you share. `!cinder groups` lists them all here (in a DM), or `!cinder groups @someone`.
• Trackers (utm_*, fbclid, si…) are removed from the links you send.
• `;;name` inserts a saved text (tag), `[18:30]` becomes a timestamp in everyone's time zone.
• Right-click a message → Apps → cinder → Remind me: cinder brings it back at the time you choose. `/cinder reminders` lists them.
• Right-click someone → Apps → cinder → About them: what cinder knows about them, your nickname for them, online alerts, reviews.
• `!cinder mods` lists the mods, `!cinder off typing` / `!cinder on typing` switches one, `!cinder settings` opens every option.
• `!cinder version` shows cinder's version, `!cinder update` installs a new one (cinder also tells you when one is out).
-# Easier: type `/cinder menu` for buttons, or right-click a message → Apps → cinder. This message is only visible to you.";

pub fn is_trash_emoji(emoji: &str) -> bool {
    emoji.trim_end_matches('\u{fe0f}') == "🗑"
}

pub fn is_command(content: &str) -> bool {
    let c = content.trim_start();
    c == PREFIX || c.starts_with("!cinder ")
}

/// Puts the message back in Phoenix's view as Discord knows it.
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

/// Forgets a message if it has a history (deleted or edited).
/// Replying 🗑️ (or `!cinder forget`) to a deleted or edited message forgets
/// it: the fastest way, since replying is one click on a message. Returns the
/// answer to show, or `None` if the reply must be sent to Discord as usual (a
/// 🗑️ reply to a message without history is a normal message).
pub fn forget_by_reply(app: &App, target: u64, content: &str) -> Result<Option<(String, Duration)>> {
    let c = content.trim();
    let explicit = c.eq_ignore_ascii_case("!cinder forget");
    if !explicit && !is_trash_emoji(c) && c != ":wastebasket:" {
        return Ok(None);
    }
    if forget_message(app, target)? {
        return Ok(Some(("🧹 Forgotten.".to_string(), FORGOTTEN_TTL)));
    }
    Ok(explicit.then(|| ("Nothing to forget: this message was never deleted or edited.".to_string(), REPLY_TTL)))
}

pub fn forget_message(app: &App, id: u64) -> Result<bool> {
    let Some(stored) = app.store.get(id)? else { return Ok(false) };
    if !stored.deleted && app.store.history(id)?.is_empty() {
        return Ok(false);
    }
    app.store.forget(id)?;
    refresh_view(app, &stored);
    info!("🧹 history of a message forgotten (channel {})", stored.channel_id);
    Ok(true)
}

/// Removes the 🗑️ reaction that Phoenix added on screen by itself.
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

/// Forgets every deleted or edited message (of one chat, or everywhere).
pub fn forget_all(app: &App, channel: Option<u64>) -> Result<usize> {
    let list = app.store.logged(channel, 5000)?;
    for (stored, _) in &list {
        app.store.forget(stored.id)?;
        refresh_view(app, stored);
    }
    info!("🧹 {} message(s) forgotten", list.len());
    Ok(list.len())
}

/// Runs a `!cinder …` command and returns the answer and how long it stays.
pub fn run(app: &Arc<App>, channel_id: u64, content: &str) -> Result<(String, Duration)> {
    let args: Vec<String> = content.split_whitespace().skip(1).map(str::to_lowercase).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if args.first() == Some(&"groups") {
        let mentioned = MENTION.captures(content).and_then(|c| c[1].parse::<u64>().ok());
        let dm_user = app.session.lock().unwrap().dm_recipients.get(&channel_id).copied();
        let text = match mentioned.or(dm_user) {
            Some(user) => mutual_groups::groups_message(app, user),
            None => "👥 Use `!cinder groups` in a DM, or mention someone: `!cinder groups @someone`.".to_string(),
        };
        return Ok((text, LIST_TTL));
    }
    let text = match args.as_slice() {
        ["clear"] => {
            let n = forget_all(app, Some(channel_id))?;
            format!("🧹 cinder forgot {n} deleted or edited message(s) in this chat.")
        }
        ["clear", "all"] => {
            let n = forget_all(app, None)?;
            format!("🧹 cinder forgot {n} deleted or edited message(s) everywhere.")
        }
        ["mods"] => return Ok((mods_message(app), LIST_TTL)),
        [state @ ("on" | "off"), name] => match Mod::find(name) {
            Some(m) => {
                let on = *state == "on";
                settings::set_mod(app, m, on);
                info!("{} {} (command)", m.id(), if on { "on" } else { "off" });
                format!("{} **{}**: {}.", if on { "✅" } else { "⬜" }, m.label(), if on { "on" } else { "off" })
            }
            None => return Ok((format!("❓ Unknown mod `{name}`.\n{}", mods_message(app)), LIST_TTL)),
        },
        ["version"] => update::describe(&app.updates.status()),
        ["update"] => update_command(app),
        ["settings"] => {
            settings::web::open_page(app);
            "⚙️ cinder's settings are open in your browser.".to_string()
        }
        _ => return Ok((HELP.to_string(), LIST_TTL)),
    };
    Ok((text, REPLY_TTL))
}

/// `!cinder update`: installs the new version if there is one, else checks.
fn update_command(app: &Arc<App>) -> String {
    let status = app.updates.status();
    let latest = status.latest.clone().unwrap_or_default();
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return "cinder cannot update right now.".to_string();
    };
    if status.available && !status.can_install {
        return format!("⬆️ cinder **{latest}** is out: download it from {}", status.page);
    }
    update::start_from_menu(app, &rt);
    if status.available {
        format!("⬆️ Installing cinder **{latest}**… Discord reconnects by itself in a few seconds.")
    } else {
        "🔎 Looking for a new version of cinder… A notification tells you what it found.".to_string()
    }
}

/// Every mod, on or off, and how to switch them.
pub fn mods_message(app: &App) -> String {
    let cfg = app.cfg();
    let mut text = String::from("**cinder mods**\n");
    for m in Mod::all() {
        let mark = if m.is_on(&cfg) { "✅" } else { "⬜" };
        text.push_str(&format!("{mark} `{}` {}\n", m.id(), m.label()));
    }
    text.push_str("-# `!cinder on <mod>` or `!cinder off <mod>` to switch one, `!cinder settings` for every option.");
    text
}

pub fn next_snowflake() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(DISCORD_EPOCH_MS);
    ((ms.saturating_sub(DISCORD_EPOCH_MS)) << 22) | (COUNTER.fetch_add(1, Ordering::Relaxed) & 0x3f_ffff)
}

pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

/// Message returned to Phoenix instead of sending: it shows cinder's answer,
/// then disappears after a few seconds.
pub fn reply(app: &Arc<App>, channel_id: u64, text: &str, nonce: Value, ttl: Duration) -> Value {
    let id = next_snowflake();
    let author = {
        let s = app.session.lock().unwrap();
        s.self_user.clone().unwrap_or_else(
            || json!({ "id": s.self_id.unwrap_or_default().to_string(), "username": "cinder", "discriminator": "0" }),
        )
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
        tokio::time::sleep(ttl).await;
        app.inject("MESSAGE_DELETE", json!({ "id": id.to_string(), "channel_id": channel_id.to_string() }));
    });
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_with_trash_forgets_the_message() {
        let app = App::for_tests();
        let msg = |id: &str, content: &str| json!({ "id": id, "channel_id": "10", "content": content, "author": { "id": "5" } });
        app.store.observe(&msg("1", "first")).unwrap();
        app.store.observe(&msg("1", "edited")).unwrap();
        app.store.observe(&msg("2", "never edited")).unwrap();

        // A 🗑️ reply to a message without history is a normal message.
        assert!(forget_by_reply(&app, 2, "🗑️").unwrap().is_none());
        // Other replies are not touched.
        assert!(forget_by_reply(&app, 1, "lol").unwrap().is_none());
        // `!cinder forget` explains when there is nothing to forget.
        assert!(forget_by_reply(&app, 2, "!cinder forget").unwrap().is_some());

        let (text, ttl) = forget_by_reply(&app, 1, " 🗑️ ").unwrap().unwrap();
        assert!(text.contains("Forgotten"));
        assert_eq!(ttl, FORGOTTEN_TTL);
        assert!(app.store.get(1).unwrap().is_none());
    }

    #[test]
    fn switches_mods_on_and_off() {
        let app = App::for_tests();
        let (text, _) = run(&app, 1, "!cinder off typing").unwrap();
        assert!(text.contains("off"), "{text}");
        assert!(!Mod::find("typing").unwrap().is_on(&app.cfg()));
        run(&app, 1, "!cinder ON Typing").unwrap();
        assert!(Mod::find("typing").unwrap().is_on(&app.cfg()));
        let (text, _) = run(&app, 1, "!cinder off nothing").unwrap();
        assert!(text.contains("Unknown mod"), "{text}");
        let (text, _) = run(&app, 1, "!cinder mods").unwrap();
        assert_eq!(text.matches('✅').count() + text.matches('⬜').count(), Mod::all().count());
    }

    #[test]
    fn recognizes_trash_and_commands() {
        assert!(is_trash_emoji("🗑️"));
        assert!(is_trash_emoji("🗑"));
        assert!(!is_trash_emoji("👍"));
        assert!(is_command("!cinder clear"));
        assert!(is_command("  !cinder"));
        assert!(!is_command("!cinderella"));
        assert!(!is_command("hello !cinder"));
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

        assert!(!forget_message(&app, 1).unwrap(), "message without history");
        assert!(forget_message(&app, 2).unwrap());
        assert!(app.store.history(2).unwrap().is_empty());
        assert_eq!(app.store.logged(Some(10), 100).unwrap().len(), 1);
        assert!(run(&app, 10, "!cinder clear").unwrap().0.contains("1 deleted"));
        assert!(app.store.logged(None, 100).unwrap().is_empty());
        assert!(run(&app, 10, "!cinder").unwrap().0.contains("cinder"));
    }

    #[test]
    fn lists_mutual_groups() {
        let app = App::for_tests();
        crate::plugins::mutual_groups::load_private_channels(
            &app,
            &[
                json!({"id": "20", "type": 3, "name": "Squad", "recipients": [{"id": "2", "username": "alice"}]}),
                json!({"id": "10", "type": 1, "recipients": [{"id": "2", "username": "alice"}]}),
            ],
        );
        // In the DM with alice.
        let (text, ttl) = run(&app, 10, "!cinder groups").unwrap();
        assert!(text.contains("1 group DM(s) in common with alice"), "{text}");
        assert!(text.contains("<#20>"));
        assert_eq!(ttl, LIST_TTL);
        // Anywhere, with a mention.
        assert!(run(&app, 99, "!cinder groups <@2>").unwrap().0.contains("<#20>"));
        assert!(run(&app, 99, "!cinder groups").unwrap().0.contains("mention someone"));
    }
}
