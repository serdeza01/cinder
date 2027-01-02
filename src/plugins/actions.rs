//! Actions on demand (from `/cinder` and the right-click menu) and the mods
//! that act by themselves on events:
//!
//! - read every server, the last deleted message (snipe), server info,
//!   someone's server permissions, the first message of a channel, raw view,
//!   link previews back on your messages, translation;
//! - settings applied to the servers you join;
//! - a voice that reads who joins or leaves your voice channel.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use http::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, info, warn};

use crate::discord_api;
use crate::plugins::guilds::{self, Guilds};
use crate::state::App;
use crate::util::{one_line, snowflake, url_encode};

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const ADMINISTRATOR: u64 = 1 << 3;

#[derive(Debug, Default)]
pub struct State {
    /// Servers known at READY (a GUILD_CREATE for another one is a server you joined).
    ready_guilds: HashSet<u64>,
    ready_done: bool,
    /// Channel → id of its last message.
    last_message: HashMap<u64, u64>,
    /// Channel → id of the last message you read.
    read: HashMap<u64, u64>,
    /// Channel → unread messages (private chats) or mentions (servers).
    unread: HashMap<u64, u32>,
    my_roles: HashMap<u64, Vec<u64>>,
    /// Your voice channel.
    my_voice: Option<u64>,
}

impl State {
    /// Your roles in a server.
    pub fn my_roles_in(&self, guild: u64) -> Vec<u64> {
        self.my_roles.get(&guild).cloned().unwrap_or_default()
    }

    /// A channel's last message, when it is newer than the known one.
    pub fn note_last_message(&mut self, channel: u64, message: u64) {
        let last = self.last_message.entry(channel).or_default();
        *last = message.max(*last);
    }

    pub fn last_message_in(&self, channel: u64) -> Option<u64> {
        self.last_message.get(&channel).copied()
    }

    /// Unread messages of a private chat.
    pub fn unread_in(&self, channel: u64) -> u32 {
        self.unread.get(&channel).copied().unwrap_or(0)
    }

    pub fn mark_read(&mut self, channel: u64, message: u64) {
        self.read.insert(channel, message);
        self.unread.remove(&channel);
    }
}

/// Server-wide permissions of these roles (with @everyone's).
pub fn base_permissions(guilds: &Guilds, guild: u64, roles: &[u64]) -> u64 {
    let Some(known) = guilds.by_id.get(&guild).map(|g| &g.roles) else { return 0 };
    let everyone = known.get(&guild).map(|r| r.permissions).unwrap_or(0);
    roles.iter().filter_map(|r| known.get(r)).fold(everyone, |p, r| p | r.permissions)
}

#[derive(Deserialize)]
struct Ready {
    d: ReadyData,
}

#[derive(Deserialize)]
struct ReadyData {
    #[serde(default)]
    guilds: Vec<Value>,
    #[serde(default)]
    private_channels: Vec<Value>,
    #[serde(default)]
    read_state: Value,
    #[serde(default)]
    merged_members: Vec<Vec<Value>>,
}

fn load_guild(st: &mut State, g: &Value) {
    for channel in g["channels"].as_array().into_iter().flatten() {
        if let (Some(c), Some(last)) = (snowflake(&channel["id"]), snowflake(&channel["last_message_id"])) {
            st.last_message.insert(c, last);
        }
    }
}

pub fn on_ready(app: &App, raw: &[u8]) -> Result<()> {
    let ready: Ready = serde_json::from_slice(raw)?;
    let self_id = app.self_id();
    let mut s = app.session.lock().unwrap();
    let st = &mut s.actions;
    *st = State::default();
    for (i, g) in ready.d.guilds.iter().enumerate() {
        if let Some(id) = snowflake(&g["id"]) {
            st.ready_guilds.insert(id);
            if let Some(me) =
                ready.d.merged_members.get(i).and_then(|list| list.iter().find(|m| snowflake(&m["user_id"]) == self_id))
            {
                st.my_roles.insert(id, me["roles"].as_array().into_iter().flatten().filter_map(snowflake).collect());
            }
        }
        load_guild(st, g);
    }
    for c in &ready.d.private_channels {
        if let (Some(id), Some(last)) = (snowflake(&c["id"]), snowflake(&c["last_message_id"])) {
            st.note_last_message(id, last);
        }
    }
    let entries =
        ready.d.read_state["entries"].as_array().or_else(|| ready.d.read_state.as_array()).cloned().unwrap_or_default();
    for e in entries {
        if let (Some(c), Some(m)) = (snowflake(&e["id"]), snowflake(&e["last_message_id"])) {
            st.read.insert(c, m);
            // Other kinds of read states (events, a server's home…) reuse ids.
            if e["read_state_type"].as_u64().unwrap_or(0) == 0 {
                if let Some(n) = e["mention_count"].as_u64().filter(|n| *n > 0) {
                    st.unread.insert(c, n.min(u32::MAX as u64) as u32);
                }
            }
        }
    }
    st.ready_done = true;
    Ok(())
}

/// Events: messages and acks (for "read all"), servers (roles, joins), voice.
/// Must run before the received mods (they keep the voice channels).
pub fn on_event(app: &Arc<App>, t: &str, d: &Value) {
    match t {
        "MESSAGE_CREATE" => {
            if let (Some(c), Some(m)) = (snowflake(&d["channel_id"]), snowflake(&d["id"])) {
                let mut s = app.session.lock().unwrap();
                s.actions.last_message.insert(c, m);
                if snowflake(&d["author"]["id"]) == s.self_id {
                    s.actions.mark_read(c, m);
                } else if s.private_channels.contains(&c) {
                    *s.actions.unread.entry(c).or_default() += 1;
                }
            }
        }
        "MESSAGE_ACK" => {
            if let (Some(c), Some(m)) = (snowflake(&d["channel_id"]), snowflake(&d["message_id"])) {
                let mut s = app.session.lock().unwrap();
                s.actions.mark_read(c, m);
                // "Mark as unread" goes back to an earlier message.
                if let Some(n) = d["mention_count"].as_u64().filter(|n| *n > 0) {
                    s.actions.unread.insert(c, n.min(u32::MAX as u64) as u32);
                }
            }
        }
        "GUILD_CREATE" => {
            let Some(id) = snowflake(&d["id"]) else { return };
            let joined = {
                let mut s = app.session.lock().unwrap();
                let st = &mut s.actions;
                load_guild(st, d);
                let joined = st.ready_done && st.ready_guilds.insert(id);
                if let Some(me) = d["members"]
                    .as_array()
                    .and_then(|list| list.iter().find(|m| snowflake(&m["user"]["id"]) == s.self_id))
                {
                    let roles = me["roles"].as_array().into_iter().flatten().filter_map(snowflake).collect();
                    s.actions.my_roles.insert(id, roles);
                }
                joined
            };
            if joined && app.cfg().mods.new_server_settings {
                let app = app.clone();
                tokio::spawn(async move {
                    match apply_new_server_settings(&app, id).await {
                        Ok(()) => {
                            app.health.acted("new-server");
                            info!("settings applied to a server you joined")
                        }
                        Err(e) => warn!("settings for the new server: {e:#}"),
                    }
                });
            }
        }
        "VOICE_STATE_UPDATE" => on_voice(app, d),
        _ => {}
    }
}

async fn apply_new_server_settings(app: &App, guild: u64) -> Result<()> {
    let c = app.cfg().new_server.clone();
    let mut body =
        json!({ "muted": c.mute, "suppress_everyone": c.suppress_everyone, "suppress_roles": c.suppress_roles });
    if c.mentions_only {
        body["message_notifications"] = json!(1);
    }
    discord_api::call(app, Method::PATCH, &format!("/users/@me/guilds/{guild}/settings"), Some(&body)).await?;
    Ok(())
}

/// Someone joined, left or moved: the narrator reads it if it is your channel.
fn on_voice(app: &App, d: &Value) {
    let Some(user) = snowflake(&d["user_id"]) else { return };
    let channel = snowflake(&d["channel_id"]);
    let (mine, previous, name) = {
        let mut s = app.session.lock().unwrap();
        if Some(user) == s.self_id {
            s.actions.my_voice = channel;
            return;
        }
        let previous = s.received.voice_channel(user);
        let name =
            s.users.get(&user).cloned().or_else(|| d["member"]["nick"].as_str().map(str::to_string)).or_else(|| {
                d["member"]["user"]["global_name"]
                    .as_str()
                    .or_else(|| d["member"]["user"]["username"].as_str())
                    .map(str::to_string)
            });
        (s.actions.my_voice, previous, name)
    };
    let cfg = app.cfg();
    let Some(mine) = mine.filter(|_| cfg.mods.vc_narrator) else { return };
    if previous == channel {
        return;
    }
    let who = name.unwrap_or_else(|| "Someone".into());
    let line = match (previous == Some(mine), channel == Some(mine)) {
        (false, true) if cfg.narrator.joins => format!("{who} joined"),
        (true, false) if channel.is_none() && cfg.narrator.leaves => format!("{who} left"),
        (true, false) if cfg.narrator.moves => format!("{who} moved away"),
        _ => return,
    };
    app.health.acted("narrator");
    speak(&line);
}

/// Says a short text with the system voice.
fn speak(text: &str) {
    let text: String = text.chars().filter(|c| !c.is_control()).take(120).collect();
    #[cfg(windows)]
    let result = crate::util::hidden_command("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.Speech; (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak($env:CINDER_SAY)",
        ])
        .env("CINDER_SAY", &text)
        .spawn();
    #[cfg(not(windows))]
    let result = std::process::Command::new("say").arg(&text).spawn();
    if let Err(e) = result {
        debug!("narrator: {e}");
    }
}

/// Marks every server channel as read. Returns how many.
pub async fn read_all(app: &App) -> Result<usize> {
    let unread: Vec<(u64, u64)> = {
        let s = app.session.lock().unwrap();
        let st = &s.actions;
        st.last_message
            .iter()
            .filter(|(c, _)| s.guilds.channel_guild.contains_key(c))
            .filter(|(c, last)| st.read.get(c).is_none_or(|r| r < last))
            .map(|(c, last)| (*c, *last))
            .collect()
    };
    for chunk in unread.chunks(100) {
        let states: Vec<Value> = chunk
            .iter()
            .map(|(c, m)| json!({ "channel_id": c.to_string(), "message_id": m.to_string(), "read_state_type": 0 }))
            .collect();
        discord_api::call(app, Method::POST, "/read-states/ack-bulk", Some(&json!({ "read_states": states }))).await?;
    }
    let mut s = app.session.lock().unwrap();
    for (c, m) in &unread {
        s.actions.read.insert(*c, *m);
    }
    Ok(unread.len())
}

pub fn created_at(id: u64) -> u64 {
    ((id >> 22) + DISCORD_EPOCH_MS) / 1000
}

/// The last deleted message cinder saw in a channel.
pub fn snipe(app: &App, channel: u64) -> String {
    let found =
        app.store.logged(Some(channel), 200).ok().and_then(|list| list.into_iter().map(|(m, _)| m).find(|m| m.deleted));
    let Some(m) = found else {
        return "🔍 cinder saw no deleted message in this chat.".into();
    };
    let author = &m.json["author"];
    let who = author["global_name"].as_str().or_else(|| author["username"].as_str()).unwrap_or("Someone");
    let content = if m.content.is_empty() {
        "*(no text, maybe an image)*".to_string()
    } else {
        m.content.chars().take(1500).collect()
    };
    format!("🔍 **{who}** deleted, <t:{}:R>:\n>>> {content}", created_at(m.id))
}

/// Facts about a server, as a card (embed), loaded fresh from Discord.
pub async fn server_info(app: &App, guild: u64) -> Result<Value> {
    let v = guilds::fetch(app, guild).await?;
    let (channels, cached) = {
        let s = app.session.lock().unwrap();
        let channels = s.guilds.channel_guild.values().filter(|x| **x == guild).count();
        (channels, s.guilds.by_id.get(&guild).cloned().unwrap_or_default())
    };
    let count = |key: &str| v[key].as_u64().map(|n| n.to_string()).unwrap_or_else(|| "?".into());
    let owner = cached.owner_id.map(|o| format!("<@{o}>")).unwrap_or_else(|| "unknown".into());
    let verification = ["None", "Low", "Medium", "High", "Highest"]
        .get(v["verification_level"].as_u64().unwrap_or(0) as usize)
        .copied()
        .unwrap_or("?");
    let mut fields = vec![
        json!({ "name": "Owner", "value": owner, "inline": true }),
        json!({ "name": "Created", "value": format!("<t:{}:D>\n<t:{}:R>", created_at(guild), created_at(guild)), "inline": true }),
        json!({ "name": "Members", "value": format!("{} ({} online)", count("approximate_member_count"), count("approximate_presence_count")), "inline": true }),
        json!({ "name": "Boosts", "value": format!("{} (level {})", count("premium_subscription_count"), count("premium_tier")), "inline": true }),
        json!({ "name": "Channels · Roles", "value": format!("{channels} · {}", cached.roles.len()), "inline": true }),
        json!({ "name": "Emojis · Stickers", "value": format!("{} · {}", cached.emojis.len(), cached.stickers.len()), "inline": true }),
        json!({ "name": "Verification", "value": verification, "inline": true }),
    ];
    if let Some(vanity) = v["vanity_url_code"].as_str() {
        fields.push(json!({ "name": "Invite", "value": format!("discord.gg/{vanity}"), "inline": true }));
    }
    let mut features: Vec<String> = v["features"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str())
        .filter(|f| {
            [
                "COMMUNITY",
                "PARTNERED",
                "VERIFIED",
                "DISCOVERABLE",
                "VANITY_URL",
                "ANIMATED_ICON",
                "BANNER",
                "ROLE_ICONS",
            ]
            .contains(f)
        })
        .map(|f| f.replace('_', " ").to_lowercase())
        .collect();
    features.sort();
    if !features.is_empty() {
        fields.push(json!({ "name": "Features", "value": features.join(", "), "inline": false }));
    }
    let mut embed = json!({
        "type": "rich",
        "title": if cached.name.is_empty() { "Server".to_string() } else { cached.name.clone() },
        "color": 0xf26b3a,
        "fields": fields,
        "footer": { "text": format!("Id {guild} · cinder") },
    });
    if let Some(text) = v["description"].as_str().filter(|d| !d.is_empty()) {
        embed["description"] = json!(text);
    }
    if let Some(icon) = &cached.icon {
        let ext = if icon.starts_with("a_") { "gif" } else { "png" };
        embed["thumbnail"] =
            json!({ "url": format!("https://cdn.discordapp.com/icons/{guild}/{icon}.{ext}?size=128") });
    }
    Ok(embed)
}

const NOTABLE: [(u64, &str); 12] = [
    (1 << 3, "Administrator"),
    (1 << 5, "Manage Server"),
    (1 << 28, "Manage Roles"),
    (1 << 4, "Manage Channels"),
    (1 << 1, "Kick Members"),
    (1 << 2, "Ban Members"),
    (1 << 40, "Timeout Members"),
    (1 << 13, "Manage Messages"),
    (1 << 17, "Mention @everyone"),
    (1 << 27, "Manage Nicknames"),
    (1 << 29, "Manage Webhooks"),
    (1 << 7, "View Audit Log"),
];

/// Someone's permissions in a server (its roles, without channel overrides).
pub async fn permissions(app: &App, guild: Option<u64>, user: u64, member_roles: &[u64]) -> String {
    let Some(guild) = guild else { return "Permissions only exist in servers.".into() };
    let known = app.session.lock().unwrap().guilds.by_id.get(&guild).is_some_and(|g| !g.roles.is_empty());
    if !known {
        if let Err(e) = guilds::fetch(app, guild).await {
            return format!("Could not load this server's roles: {e:#}");
        }
    }
    let s = app.session.lock().unwrap();
    let Some(roles) = s.guilds.by_id.get(&guild).map(|g| &g.roles) else {
        return "cinder does not know this server's roles yet.".into();
    };
    if s.guilds.by_id.get(&guild).and_then(|g| g.owner_id) == Some(user) {
        return format!("👑 <@{user}> owns this server: every permission.");
    }
    let mut perms = roles.get(&guild).map(|r| r.permissions).unwrap_or_default();
    let mut names = Vec::new();
    for r in member_roles {
        if let Some(role) = roles.get(r) {
            perms |= role.permissions;
            names.push(role.name.clone());
        }
    }
    if perms & ADMINISTRATOR != 0 {
        return format!("🛡️ <@{user}> is an **Administrator**: every permission.\nRoles: {}", names.join(", "));
    }
    let notable: Vec<&str> = NOTABLE.iter().filter(|(bit, _)| perms & bit != 0).map(|(_, n)| *n).collect();
    format!(
        "🛡️ **Permissions of <@{user}>** (server-wide)\n{}\nRoles: {}",
        if notable.is_empty() { "No moderation permission.".to_string() } else { notable.join(" · ") },
        if names.is_empty() { "none".to_string() } else { names.join(", ") }
    )
}

/// Roles of a member: from the interaction, or yours.
pub fn my_roles(app: &App, guild: u64) -> Vec<u64> {
    app.session.lock().unwrap().actions.my_roles.get(&guild).cloned().unwrap_or_default()
}

/// A link to the first message of a channel.
pub async fn first_message(app: &App, guild: Option<u64>, channel: u64) -> Result<String> {
    let list =
        discord_api::call(app, Method::GET, &format!("/channels/{channel}/messages?after=0&limit=1"), None).await?;
    let first = list.as_array().and_then(|l| l.first()).context("this channel has no message")?;
    let id = snowflake(&first["id"]).context("no id")?;
    let place = guild.map(|g| g.to_string()).unwrap_or_else(|| "@me".into());
    Ok(format!("⬆️ First message (<t:{}:D>): https://discord.com/channels/{place}/{channel}/{id}", created_at(id)))
}

/// A message as raw JSON.
pub fn raw(message: &Value) -> String {
    let pretty = serde_json::to_string_pretty(message).unwrap_or_default();
    let cut: String = pretty.chars().take(1900).collect();
    format!("```json\n{cut}{}\n```", if cut.len() < pretty.len() { "\n…" } else { "" })
}

/// Shows the link previews of a message again (yours, or with Manage Messages).
pub async fn unsuppress(app: &App, channel: u64, message: &Value) -> Result<String> {
    let id = snowflake(&message["id"]).context("no message")?;
    let flags = message["flags"].as_u64().unwrap_or(0);
    if flags & SUPPRESS_EMBEDS == 0 {
        return Ok("This message's previews are not hidden.".into());
    }
    discord_api::call(
        app,
        Method::PATCH,
        &format!("/channels/{channel}/messages/{id}"),
        Some(&json!({ "flags": flags & !SUPPRESS_EMBEDS })),
    )
    .await?;
    Ok("🔗 The link previews are back.".into())
}

/// Translates a text with Google Translate (the free endpoint Vencord uses).
pub async fn translate(text: &str, target: &str) -> Result<String> {
    if text.trim().is_empty() {
        bail!("there is no text to translate");
    }
    let target = if target.trim().is_empty() { "en" } else { target.trim() };
    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={}&dt=t&q={}",
        url_encode(target),
        url_encode(text)
    );
    let client = reqwest::Client::builder().use_rustls_tls().timeout(std::time::Duration::from_secs(15)).build()?;
    let v: Value = serde_json::from_slice(&client.get(url).send().await?.error_for_status()?.bytes().await?)?;
    let translated: String = v[0].as_array().into_iter().flatten().filter_map(|part| part[0].as_str()).collect();
    let from = v[2].as_str().unwrap_or("?");
    if translated.is_empty() {
        bail!("no translation");
    }
    Ok(format!("🌐 **{from} → {target}**\n{}", one_line(&translated, 1800).replace(" ↵ ", "\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(app: &App) {
        app.session.lock().unwrap().self_id = Some(1);
        let raw = json!({ "op": 0, "t": "READY", "d": {
            "guilds": [{ "id": "10", "roles": [
                { "id": "10", "name": "@everyone", "permissions": "1024" },
                { "id": "20", "name": "Mods", "permissions": ((1u64 << 13) | (1u64 << 1)).to_string() }
            ], "channels": [{ "id": "11", "last_message_id": "500" }, { "id": "12", "last_message_id": "300" }] }],
            "merged_members": [[{ "user_id": "1", "roles": ["20"] }]],
            "read_state": { "entries": [{ "id": "11", "last_message_id": "400" }, { "id": "12", "last_message_id": "300" }] }
        }});
        let raw = serde_json::to_vec(&raw).unwrap();
        guilds::on_ready(app, &raw).unwrap();
        on_ready(app, &raw).unwrap();
    }

    #[tokio::test]
    async fn computes_permissions_from_roles() {
        let app = App::for_tests();
        ready(&app);
        assert_eq!(my_roles(&app, 10), vec![20]);
        let text = permissions(&app, Some(10), 1, &[20]).await;
        assert!(text.contains("Kick Members") && text.contains("Manage Messages") && text.contains("Mods"), "{text}");
        assert!(permissions(&app, None, 1, &[]).await.contains("only exist"));
    }

    #[test]
    fn knows_what_is_unread() {
        let app = App::for_tests();
        ready(&app);
        let s = app.session.lock().unwrap();
        let st = &s.actions;
        let unread: Vec<u64> =
            st.last_message.iter().filter(|(c, l)| st.read.get(c).is_none_or(|r| r < l)).map(|(c, _)| *c).collect();
        assert_eq!(unread, vec![11]);
    }

    #[test]
    fn raw_view_is_short_enough() {
        let big = json!({ "content": "x".repeat(5000) });
        assert!(raw(&big).chars().count() < 2000);
        assert_eq!(created_at(175928847299117063), 1462015105);
    }
}
