//! What cinder knows about your servers: names, owners, emojis, stickers and
//! which channel belongs to which server. Read from READY and kept up to date
//! with the gateway events. Used by Fake Nitro, the owner crown and the
//! notifications.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde::Deserialize;
use serde_json::Value;

use crate::state::App;
use crate::util::snowflake;

#[derive(Debug, Default)]
pub struct Guild {
    pub name: String,
    pub owner_id: Option<u64>,
    pub emojis: HashSet<u64>,
    pub stickers: HashSet<u64>,
}

#[derive(Debug, Default)]
pub struct Guilds {
    pub by_id: HashMap<u64, Guild>,
    /// Channel (and thread) → server.
    pub channel_guild: HashMap<u64, u64>,
    /// Channel names (servers).
    pub channel_names: HashMap<u64, String>,
    /// Your real Nitro level (0 = none), whatever Phoenix is told.
    pub premium_type: u64,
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
    user: Value,
}

fn ids(list: &Value) -> impl Iterator<Item = u64> + '_ {
    list.as_array().into_iter().flatten().filter_map(|x| snowflake(&x["id"]))
}

/// Reads a server object (READY, GUILD_CREATE): fields may be at the top or
/// under `properties`.
fn load_guild(g: &mut Guilds, v: &Value) {
    let Some(id) = snowflake(&v["id"]) else { return };
    let props = if v["properties"].is_object() { &v["properties"] } else { v };
    let guild = g.by_id.entry(id).or_default();
    if let Some(name) = props["name"].as_str() {
        guild.name = name.to_string();
    }
    if let Some(owner) = snowflake(&props["owner_id"]) {
        guild.owner_id = Some(owner);
    }
    if v["emojis"].is_array() {
        guild.emojis = ids(&v["emojis"]).collect();
    }
    if v["stickers"].is_array() {
        guild.stickers = ids(&v["stickers"]).collect();
    }
    for list in [&v["channels"], &v["threads"]] {
        for channel in list.as_array().into_iter().flatten() {
            let Some(channel_id) = snowflake(&channel["id"]) else { continue };
            g.channel_guild.insert(channel_id, id);
            if let Some(name) = channel["name"].as_str() {
                g.channel_names.insert(channel_id, name.to_string());
            }
        }
    }
}

pub fn on_ready(app: &App, raw: &[u8]) -> Result<()> {
    let ready: Ready = serde_json::from_slice(raw)?;
    let mut s = app.session.lock().unwrap();
    let g = &mut s.guilds;
    g.by_id.clear();
    g.premium_type = ready.d.user["premium_type"].as_u64().unwrap_or_default();
    for guild in &ready.d.guilds {
        load_guild(g, guild);
    }
    Ok(())
}

/// Server events, and messages (which tell which server a channel is in).
pub fn on_event(app: &App, t: &str, d: &Value) {
    let mut s = app.session.lock().unwrap();
    let g = &mut s.guilds;
    let guild_id = snowflake(&d["guild_id"]);
    match t {
        "GUILD_CREATE" | "GUILD_UPDATE" => load_guild(g, d),
        "GUILD_DELETE" => {
            if let Some(id) = snowflake(&d["id"]) {
                g.by_id.remove(&id);
            }
        }
        "GUILD_EMOJIS_UPDATE" => {
            if let Some(id) = guild_id {
                g.by_id.entry(id).or_default().emojis = ids(&d["emojis"]).collect();
            }
        }
        "GUILD_STICKERS_UPDATE" => {
            if let Some(id) = guild_id {
                g.by_id.entry(id).or_default().stickers = ids(&d["stickers"]).collect();
            }
        }
        "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" => {
            if let (Some(channel), Some(guild)) = (snowflake(&d["id"]), guild_id) {
                g.channel_guild.insert(channel, guild);
                if let Some(name) = d["name"].as_str() {
                    g.channel_names.insert(channel, name.to_string());
                }
            }
        }
        "MESSAGE_CREATE" => {
            if let (Some(channel), Some(guild)) = (snowflake(&d["channel_id"]), guild_id) {
                g.channel_guild.insert(channel, guild);
            }
        }
        _ => {}
    }
}

/// "general (My server)", or None if unknown.
pub fn describe_channel(app: &App, channel: u64) -> Option<(String, String)> {
    let s = app.session.lock().unwrap();
    let name = s.guilds.channel_names.get(&channel)?.clone();
    let guild = s.guilds.channel_guild.get(&channel).and_then(|g| s.guilds.by_id.get(g)).map(|g| g.name.clone());
    Some((name, guild.unwrap_or_default()))
}

pub fn guild_name(app: &App, guild: u64) -> Option<String> {
    app.session.lock().unwrap().guilds.by_id.get(&guild).map(|g| g.name.clone()).filter(|n| !n.is_empty())
}

/// The server of a channel, if cinder knows it.
pub fn guild_id(app: &App, channel: u64) -> Option<u64> {
    app.session.lock().unwrap().guilds.channel_guild.get(&channel).copied()
}

pub fn has_nitro(app: &App) -> bool {
    app.session.lock().unwrap().guilds.premium_type > 0
}

/// Can you use this custom emoji (or sticker) in this channel without Nitro?
pub fn usable_without_nitro(app: &App, channel: u64, id: u64, sticker: bool) -> bool {
    let s = app.session.lock().unwrap();
    let Some(guild) = s.guilds.channel_guild.get(&channel) else { return false };
    s.guilds.by_id.get(guild).is_some_and(|g| if sticker { g.stickers.contains(&id) } else { g.emojis.contains(&id) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn guild_of(app: &App, channel: u64) -> Option<u64> {
        app.session.lock().unwrap().guilds.channel_guild.get(&channel).copied()
    }

    #[test]
    fn reads_servers_from_ready_and_events() {
        let app = App::for_tests();
        let ready = json!({ "op": 0, "t": "READY", "d": {
            "user": { "id": "1", "premium_type": 0 },
            "guilds": [
                { "id": "10", "properties": { "name": "Lab", "owner_id": "7" }, "emojis": [{ "id": "100" }], "stickers": [], "channels": [{ "id": "11" }] },
                { "id": "20", "name": "Old style", "owner_id": "8", "emojis": [], "channels": [{ "id": "21" }], "threads": [{ "id": "22" }] }
            ]
        }});
        on_ready(&app, &serde_json::to_vec(&ready).unwrap()).unwrap();
        assert_eq!(guild_of(&app, 11), Some(10));
        assert_eq!(guild_of(&app, 22), Some(20));
        assert_eq!(guild_name(&app, 10).as_deref(), Some("Lab"));
        assert!(usable_without_nitro(&app, 11, 100, false));
        assert!(!usable_without_nitro(&app, 21, 100, false));
        assert!(!has_nitro(&app));

        on_event(&app, "GUILD_EMOJIS_UPDATE", &json!({ "guild_id": "20", "emojis": [{ "id": "200" }] }));
        assert!(usable_without_nitro(&app, 21, 200, false));
        on_event(&app, "MESSAGE_CREATE", &json!({ "guild_id": "20", "channel_id": "23" }));
        assert_eq!(guild_of(&app, 23), Some(20));
        on_event(&app, "GUILD_DELETE", &json!({ "id": "20" }));
        assert!(guild_name(&app, 20).is_none());
    }
}
