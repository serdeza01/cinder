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
use crate::state::App;
use crate::util::{one_line, snowflake, url_encode};

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const ADMINISTRATOR: u64 = 1 << 3;

#[derive(Debug, Clone)]
struct Role {
    name: String,
    permissions: u64,
}

#[derive(Debug, Default)]
pub struct State {
    /// Servers known at READY (a GUILD_CREATE for another one is a server you joined).
    ready_guilds: HashSet<u64>,
    ready_done: bool,
    /// Channel → id of its last message.
    last_message: HashMap<u64, u64>,
    /// Channel → id of the last message you read.
    read: HashMap<u64, u64>,
    roles: HashMap<u64, HashMap<u64, Role>>,
    my_roles: HashMap<u64, Vec<u64>>,
    /// Your voice channel.
    my_voice: Option<u64>,
}

impl State {
    /// Your roles in a server.
    pub fn my_roles_in(&self, guild: u64) -> Vec<u64> {
        self.my_roles.get(&guild).cloned().unwrap_or_default()
    }

    /// Server-wide permissions of these roles (with @everyone's).
    pub fn base_permissions(&self, guild: u64, roles: &[u64]) -> u64 {
        let Some(known) = self.roles.get(&guild) else { return 0 };
        let everyone = known.get(&guild).map(|r| r.permissions).unwrap_or(0);
        roles.iter().filter_map(|r| known.get(r)).fold(everyone, |p, r| p | r.permissions)
    }

    #[cfg(test)]
    pub fn set_roles_for_tests(&mut self, guild: u64, everyone: u64) {
        self.roles.entry(guild).or_default().insert(guild, Role { name: "@everyone".into(), permissions: everyone });
    }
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
    read_state: Value,
    #[serde(default)]
    merged_members: Vec<Vec<Value>>,
}

fn load_guild(st: &mut State, g: &Value) {
    let Some(id) = snowflake(&g["id"]) else { return };
    if let Some(roles) = g["roles"].as_array() {
        let map = roles
            .iter()
            .filter_map(|r| {
                let rid = snowflake(&r["id"])?;
                let permissions =
                    r["permissions"].as_str().and_then(|p| p.parse().ok()).or_else(|| r["permissions"].as_u64())?;
                Some((rid, Role { name: r["name"].as_str().unwrap_or_default().to_string(), permissions }))
            })
            .collect();
        st.roles.insert(id, map);
    }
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
    let entries =
        ready.d.read_state["entries"].as_array().or_else(|| ready.d.read_state.as_array()).cloned().unwrap_or_default();
    for e in entries {
        if let (Some(c), Some(m)) = (snowflake(&e["id"]), snowflake(&e["last_message_id"])) {
            st.read.insert(c, m);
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
                    s.actions.read.insert(c, m);
                }
            }
        }
        "MESSAGE_ACK" => {
            if let (Some(c), Some(m)) = (snowflake(&d["channel_id"]), snowflake(&d["message_id"])) {
                app.session.lock().unwrap().actions.read.insert(c, m);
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
                        Ok(()) => info!("settings applied to a server you joined"),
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

fn created_at(id: u64) -> u64 {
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

/// Facts about a server.
pub fn server_info(app: &App, guild: u64) -> String {
    let s = app.session.lock().unwrap();
    let Some(g) = s.guilds.by_id.get(&guild) else {
        return "This is not a server (or cinder does not know it yet).".into();
    };
    let channels = s.guilds.channel_guild.values().filter(|x| **x == guild).count();
    let roles = s.actions.roles.get(&guild).map(HashMap::len).unwrap_or_default();
    let owner = g.owner_id.map(|o| format!("<@{o}>")).unwrap_or_else(|| "unknown".into());
    format!(
        "🏠 **{}**\nOwner: {owner}\nCreated: <t:{}:D> (<t:{}:R>)\nChannels: {channels} · Roles: {roles} · Emojis: {} · Stickers: {}\nId: `{guild}`",
        g.name,
        created_at(guild),
        created_at(guild),
        g.emojis.len(),
        g.stickers.len()
    )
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
pub fn permissions(app: &App, guild: Option<u64>, user: u64, member_roles: &[u64]) -> String {
    let Some(guild) = guild else { return "Permissions only exist in servers.".into() };
    let s = app.session.lock().unwrap();
    let Some(roles) = s.actions.roles.get(&guild) else {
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
        on_ready(app, &serde_json::to_vec(&raw).unwrap()).unwrap();
    }

    #[test]
    fn computes_permissions_from_roles() {
        let app = App::for_tests();
        ready(&app);
        assert_eq!(my_roles(&app, 10), vec![20]);
        let text = permissions(&app, Some(10), 1, &[20]);
        assert!(text.contains("Kick Members") && text.contains("Manage Messages") && text.contains("Mods"), "{text}");
        assert!(permissions(&app, None, 1, &[]).contains("only exist"));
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
