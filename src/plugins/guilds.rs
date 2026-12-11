//! What cinder knows about your servers: names, owners, icons, roles,
//! emojis, stickers, and which channel belongs to which server. Used by Fake
//! Nitro, the owner crown, permissions, server info and the notifications.
//!
//! Phoenix keeps servers in its own cache and tells Discord which versions it
//! has (`guild_versions`): READY then only carries what changed
//! (`data_mode: "partial"`). So cinder also keeps a cache on disk
//! (`guilds.json`), and fills the gaps by asking Discord's API in the
//! background, one server every few seconds, at most once a day per server.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, info};

use crate::discord_api;
use crate::state::App;
use crate::util::{now_secs, snowflake};

/// Between two servers fetched in the background.
const FETCH_SPACING: Duration = Duration::from_secs(3);
/// A server is fetched again after this long.
const REFRESH_SECS: i64 = 24 * 3600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Role {
    pub name: String,
    pub permissions: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Guild {
    pub name: String,
    pub owner_id: Option<u64>,
    pub icon: Option<String>,
    pub emojis: HashSet<u64>,
    pub stickers: HashSet<u64>,
    pub roles: HashMap<u64, Role>,
    /// When the full data was last received (seconds since 1970, 0 = never).
    pub complete_at: i64,
}

#[derive(Debug, Default)]
pub struct Guilds {
    pub by_id: HashMap<u64, Guild>,
    /// Servers you are in (from READY).
    pub joined: Vec<u64>,
    /// Channel (and thread) → server.
    pub channel_guild: HashMap<u64, u64>,
    /// Channel names (servers).
    pub channel_names: HashMap<u64, String>,
    /// Your real Nitro level (0 = none), whatever Phoenix is told.
    pub premium_type: u64,
    loaded_from_disk: bool,
}

/// What is kept on disk.
#[derive(Serialize, Deserialize, Default)]
struct DiskCache {
    guilds: HashMap<u64, Guild>,
    channel_guild: HashMap<u64, u64>,
    channel_names: HashMap<u64, String>,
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

fn roles(list: &Value) -> HashMap<u64, Role> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let id = snowflake(&r["id"])?;
            let permissions =
                r["permissions"].as_str().and_then(|p| p.parse().ok()).or_else(|| r["permissions"].as_u64())?;
            Some((id, Role { name: r["name"].as_str().unwrap_or_default().to_string(), permissions }))
        })
        .collect()
}

fn load_channels(g: &mut Guilds, guild: u64, list: &Value) {
    for channel in list.as_array().into_iter().flatten() {
        let Some(channel_id) = snowflake(&channel["id"]) else { continue };
        g.channel_guild.insert(channel_id, guild);
        if let Some(name) = channel["name"].as_str() {
            g.channel_names.insert(channel_id, name.to_string());
        }
    }
}

/// Reads a server object (READY, GUILD_CREATE, or the API): fields may be at
/// the top or under `properties`; a partial one only has `partial_updates`.
fn load_guild(g: &mut Guilds, v: &Value) {
    let Some(id) = snowflake(&v["id"]) else { return };
    let partial = v["data_mode"] == "partial";
    let src = if partial && v["partial_updates"].is_object() { &v["partial_updates"] } else { v };
    let props = if src["properties"].is_object() { &src["properties"] } else { src };
    {
        let guild = g.by_id.entry(id).or_default();
        if let Some(name) = props["name"].as_str() {
            guild.name = name.to_string();
        }
        if let Some(owner) = snowflake(&props["owner_id"]) {
            guild.owner_id = Some(owner);
        }
        if let Some(icon) = props["icon"].as_str() {
            guild.icon = Some(icon.to_string());
        }
        if src["emojis"].is_array() {
            let list: HashSet<u64> = ids(&src["emojis"]).collect();
            if partial {
                guild.emojis.extend(list)
            } else {
                guild.emojis = list
            }
        }
        if src["stickers"].is_array() {
            let list: HashSet<u64> = ids(&src["stickers"]).collect();
            if partial {
                guild.stickers.extend(list)
            } else {
                guild.stickers = list
            }
        }
        if src["roles"].is_array() {
            let list = roles(&src["roles"]);
            if partial {
                guild.roles.extend(list)
            } else {
                guild.roles = list
            }
        }
        if !partial && guild.owner_id.is_some() && !guild.roles.is_empty() {
            guild.complete_at = now_secs();
        }
    }
    for key in ["channels", "threads"] {
        load_channels(g, id, &src[key]);
    }
}

fn cache_path(app: &App) -> std::path::PathBuf {
    app.paths.root.join("guilds.json")
}

fn load_disk_cache(app: &App, g: &mut Guilds) {
    if g.loaded_from_disk {
        return;
    }
    g.loaded_from_disk = true;
    let Ok(text) = std::fs::read(cache_path(app)) else { return };
    match serde_json::from_slice::<DiskCache>(&text) {
        Ok(cache) => {
            for (id, guild) in cache.guilds {
                g.by_id.entry(id).or_insert(guild);
            }
            for (c, gid) in cache.channel_guild {
                g.channel_guild.entry(c).or_insert(gid);
            }
            for (c, name) in cache.channel_names {
                g.channel_names.entry(c).or_insert(name);
            }
        }
        Err(e) => debug!("server cache: {e}"),
    }
}

fn save_disk_cache(app: &App) {
    let cache = {
        let s = app.session.lock().unwrap();
        let g = &s.guilds;
        let joined: HashSet<u64> = g.joined.iter().copied().collect();
        DiskCache {
            guilds: g.by_id.iter().filter(|(id, _)| joined.contains(id)).map(|(id, x)| (*id, x.clone())).collect(),
            channel_guild: g
                .channel_guild
                .iter()
                .filter(|(_, gid)| joined.contains(gid))
                .map(|(c, x)| (*c, *x))
                .collect(),
            channel_names: g.channel_names.clone(),
        }
    };
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = std::fs::write(cache_path(app), bytes);
    }
}

pub fn on_ready(app: &App, raw: &[u8]) -> Result<()> {
    let ready: Ready = serde_json::from_slice(raw)?;
    let mut s = app.session.lock().unwrap();
    let g = &mut s.guilds;
    load_disk_cache(app, g);
    g.premium_type = ready.d.user["premium_type"].as_u64().unwrap_or_default();
    g.joined = ready.d.guilds.iter().filter_map(|x| snowflake(&x["id"])).collect();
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
        "GUILD_CREATE" | "GUILD_UPDATE" => {
            if let Some(id) = snowflake(&d["id"]).filter(|id| !g.joined.contains(id)) {
                g.joined.push(id);
            }
            load_guild(g, d);
        }
        "GUILD_DELETE" => {
            if let Some(id) = snowflake(&d["id"]) {
                g.by_id.remove(&id);
                g.joined.retain(|x| *x != id);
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

/// Asks Discord for a server's details and channels. Returns the server as
/// the API gives it (with member counts).
pub async fn fetch(app: &App, guild: u64) -> Result<Value> {
    let v = discord_api::call(app, http::Method::GET, &format!("/guilds/{guild}?with_counts=true"), None).await?;
    let channels = discord_api::call(app, http::Method::GET, &format!("/guilds/{guild}/channels"), None).await.ok();
    {
        let mut s = app.session.lock().unwrap();
        let g = &mut s.guilds;
        load_guild(g, &v);
        if let Some(channels) = &channels {
            load_channels(g, guild, channels);
        }
        if let Some(x) = g.by_id.get_mut(&guild) {
            x.complete_at = now_secs();
        }
    }
    Ok(v)
}

/// Fills the servers cinder knows little about, slowly, in the background.
pub async fn run(app: Arc<App>) {
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        let todo: Vec<u64> = {
            let s = app.session.lock().unwrap();
            let g = &s.guilds;
            let now = now_secs();
            g.joined
                .iter()
                .filter(|id| g.by_id.get(id).is_none_or(|x| now - x.complete_at > REFRESH_SECS))
                .copied()
                .collect()
        };
        if !todo.is_empty() {
            info!("server details: {} server(s) to complete", todo.len());
        }
        let mut done = 0;
        for guild in todo {
            match fetch(&app, guild).await {
                Ok(_) => done += 1,
                Err(e) => debug!("server details: {e:#}"),
            }
            if done % 10 == 0 {
                save_disk_cache(&app);
            }
            tokio::time::sleep(FETCH_SPACING).await;
        }
        if done > 0 {
            save_disk_cache(&app);
        }
        tokio::time::sleep(Duration::from_secs(600)).await;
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
                { "id": "10", "properties": { "name": "Lab", "owner_id": "7" }, "emojis": [{ "id": "100" }], "stickers": [], "channels": [{ "id": "11" }],
                  "roles": [{ "id": "10", "name": "@everyone", "permissions": "1024" }] },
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
        assert_eq!(app.session.lock().unwrap().guilds.by_id[&10].roles[&10].permissions, 1024);

        on_event(&app, "GUILD_EMOJIS_UPDATE", &json!({ "guild_id": "20", "emojis": [{ "id": "200" }] }));
        assert!(usable_without_nitro(&app, 21, 200, false));
        on_event(&app, "MESSAGE_CREATE", &json!({ "guild_id": "20", "channel_id": "23" }));
        assert_eq!(guild_of(&app, 23), Some(20));
        on_event(&app, "GUILD_DELETE", &json!({ "id": "20" }));
        assert!(guild_name(&app, 20).is_none());
    }

    #[test]
    fn partial_ready_keeps_what_is_known() {
        let app = App::for_tests();
        {
            let mut s = app.session.lock().unwrap();
            let g = &mut s.guilds;
            g.loaded_from_disk = true;
            g.by_id.insert(10, Guild { name: "Cached".into(), owner_id: Some(7), ..Default::default() });
        }
        let ready = json!({ "op": 0, "t": "READY", "d": {
            "user": { "id": "1" },
            "guilds": [{ "id": "10", "data_mode": "partial", "partial_updates": { "emojis": [{ "id": "100" }], "channels": [{ "id": "11", "name": "new" }] } }]
        }});
        on_ready(&app, &serde_json::to_vec(&ready).unwrap()).unwrap();
        assert_eq!(guild_name(&app, 10).as_deref(), Some("Cached"));
        assert!(usable_without_nitro(&app, 11, 100, false));
        assert_eq!(describe_channel(&app, 11), Some(("new".into(), "Cached".into())));
    }
}
