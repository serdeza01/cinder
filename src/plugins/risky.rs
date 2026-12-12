//! Mods that go further against Discord's rules than the others (off by
//! default, warned about in the settings), like their Vencord versions:
//!
//! - Show hidden channels: channels you cannot see are listed with 🔒 (their
//!   messages stay out of reach: Discord does not send them). Since 2026
//!   Discord hides most of them itself ("obfuscated" channels): their name,
//!   topic and permissions are replaced, only their place in the list is
//!   left. They show as "🔒 hidden".
//! - Experiments: Phoenix is told your account belongs to Discord's staff,
//!   which may show its experiments and developer options.

use serde_json::{json, Value};

use crate::state::App;
use crate::util::snowflake;

const VIEW_CHANNEL: u64 = 1 << 10;
const ADMINISTRATOR: u64 = 1 << 3;
const STAFF: u64 = 1;
const LOCK: &str = "🔒 ";
/// Channel flag of a channel whose details Discord hid.
const OBFUSCATED: u64 = 1 << 17;
/// The name Discord gives such a channel.
const OBFUSCATED_NAME: &str = "___hidden___";
/// What cinder shows instead.
const HIDDEN_NAME: &str = "🔒 hidden";
/// Written once channels were revealed: Phoenix keeps them in its cache, so
/// after the mod is turned off it needs every server in full once more.
const REVEALED_MARKER: &str = "hidden-channels-shown";

/// Identify (op 2): with hidden channels on, Phoenix's server cache versions
/// are dropped, so that Discord sends every server in full (a partial READY
/// has no channels to reveal). Also once after the mod is turned off, so
/// that revealed channels leave Phoenix's cache.
pub fn identify(app: &App, text: &str) -> Option<String> {
    let marker = app.paths.root.join(REVEALED_MARKER);
    let on = app.cfg().mods.show_hidden_channels;
    if !(on || marker.exists()) || !text.contains("\"op\":2") {
        return None;
    }
    let mut v: Value = serde_json::from_str(text).ok()?;
    if v["op"] != 2 {
        return None;
    }
    if !on {
        let _ = std::fs::remove_file(&marker);
    }
    let versions = v.pointer_mut("/d/client_state/guild_versions").and_then(Value::as_object_mut)?;
    if versions.is_empty() {
        return None;
    }
    versions.clear();
    Some(v.to_string())
}

pub fn wants_ready_patch(app: &App) -> bool {
    let m = &app.cfg().mods;
    m.show_hidden_channels || m.experiments
}

/// READY: the staff flag, and the hidden channels of every server.
pub fn patch_ready(app: &App, v: &mut Value) -> bool {
    let cfg = app.cfg();
    let mut changed = false;
    if cfg.mods.experiments {
        if let Some(user) = v.pointer_mut("/d/user").and_then(Value::as_object_mut) {
            for key in ["flags", "public_flags"] {
                let flags = user.get(key).and_then(Value::as_u64).unwrap_or(0);
                user.insert(key.into(), json!(flags | STAFF));
            }
            changed = true;
            app.health.acted("experiments");
        }
    }
    if cfg.mods.show_hidden_channels {
        for guild in v.pointer_mut("/d/guilds").and_then(Value::as_array_mut).into_iter().flatten() {
            changed |= reveal_channels(app, guild);
        }
    }
    changed
}

fn num(v: &Value) -> u64 {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64()).unwrap_or(0)
}

/// Can you see this channel? `base` is your server-wide permissions.
fn can_view(channel: &Value, guild: u64, me: u64, my_roles: &[u64], base: u64) -> bool {
    if base & ADMINISTRATOR != 0 {
        return true;
    }
    let mut perms = base;
    let overwrites: Vec<&Value> = channel["permission_overwrites"].as_array().into_iter().flatten().collect();
    if let Some(o) = overwrites.iter().find(|o| snowflake(&o["id"]) == Some(guild)) {
        perms &= !num(&o["deny"]);
        perms |= num(&o["allow"]);
    }
    let (mut deny, mut allow) = (0, 0);
    for o in overwrites.iter().filter(|o| snowflake(&o["id"]).is_some_and(|id| id != guild && my_roles.contains(&id))) {
        deny |= num(&o["deny"]);
        allow |= num(&o["allow"]);
    }
    perms = (perms & !deny) | allow;
    if let Some(o) = overwrites.iter().find(|o| snowflake(&o["id"]) == Some(me)) {
        perms = (perms & !num(&o["deny"])) | num(&o["allow"]);
    }
    perms & VIEW_CHANNEL != 0
}

/// Did Discord hide this channel's details?
fn is_obfuscated(channel: &Value) -> bool {
    num(&channel["flags"]) & OBFUSCATED != 0 || channel["name"].as_str() == Some(OBFUSCATED_NAME)
}

/// What is needed to tell whether you can see a server's channels.
struct Viewer {
    guild: u64,
    me: u64,
    roles: Vec<u64>,
    base: u64,
    /// The server's roles are known: permissions can be computed. Otherwise
    /// only the channels Discord hid are revealed.
    roles_known: bool,
}

/// `None` when nothing should be revealed in this server (mod off, unknown
/// account, or you own it).
fn viewer(app: &App, guild: u64) -> Option<Viewer> {
    if !app.cfg().mods.show_hidden_channels {
        return None;
    }
    let s = app.session.lock().unwrap();
    let me = s.self_id?;
    let known = s.guilds.by_id.get(&guild);
    if known.and_then(|g| g.owner_id) == Some(me) {
        return None;
    }
    let roles = s.actions.my_roles_in(guild);
    let base = crate::plugins::actions::base_permissions(&s.guilds, guild, &roles);
    let roles_known = known.is_some_and(|g| !g.roles.is_empty());
    Some(Viewer { guild, me, roles, base, roles_known })
}

/// Lists one hidden channel with 🔒. Returns whether it changed.
fn reveal_channel(channel: &mut Value, viewer: &Viewer) -> bool {
    let obfuscated = is_obfuscated(channel);
    let hidden =
        obfuscated || (viewer.roles_known && !can_view(channel, viewer.guild, viewer.me, &viewer.roles, viewer.base));
    if !hidden {
        return false;
    }
    let Some(obj) = channel.as_object_mut() else { return false };
    let flags = num(obj.get("flags").unwrap_or(&Value::Null));
    if flags & OBFUSCATED != 0 {
        // Phoenix leaves out the channels with this flag.
        obj.insert("flags".into(), json!(flags & !OBFUSCATED));
    }
    let list = obj.entry("permission_overwrites").or_insert_with(|| json!([]));
    if let Some(list) = list.as_array_mut() {
        for o in list.iter_mut() {
            let deny = num(&o["deny"]);
            if deny & VIEW_CHANNEL != 0 {
                if let Some(o) = o.as_object_mut() {
                    o.insert("deny".into(), json!((deny & !VIEW_CHANNEL).to_string()));
                }
            }
        }
        let guild = viewer.guild.to_string();
        match list.iter_mut().find(|o| snowflake(&o["id"]) == Some(viewer.guild)).and_then(Value::as_object_mut) {
            Some(everyone) => {
                let allow = num(everyone.get("allow").unwrap_or(&Value::Null)) | VIEW_CHANNEL;
                everyone.insert("allow".into(), json!(allow.to_string()));
            }
            None => list.push(json!({ "id": guild, "type": 0, "allow": VIEW_CHANNEL.to_string(), "deny": "0" })),
        }
    }
    let name = obj.get("name").and_then(Value::as_str).unwrap_or_default();
    if obfuscated || name.is_empty() {
        obj.insert("name".into(), json!(HIDDEN_NAME));
    } else if !name.starts_with(LOCK) {
        let locked = format!("{LOCK}{name}");
        obj.insert("name".into(), json!(locked));
    }
    true
}

/// Remembers that Phoenix got revealed channels (see [`identify`]).
fn revealed(app: &App) {
    app.health.acted("hidden-channels");
    let marker = app.paths.root.join(REVEALED_MARKER);
    if !marker.exists() {
        let _ = std::fs::write(marker, "");
    }
}

/// Lists a server's hidden channels with 🔒. Returns whether any changed.
pub fn reveal_channels(app: &App, guild: &mut Value) -> bool {
    let Some(guild_id) = snowflake(&guild["id"]) else { return false };
    let Some(viewer) = viewer(app, guild_id) else { return false };
    let mut changed = false;
    for channel in guild.get_mut("channels").and_then(Value::as_array_mut).into_iter().flatten() {
        changed |= reveal_channel(channel, &viewer);
    }
    if changed {
        revealed(app);
    }
    changed
}

/// `CHANNEL_CREATE` / `CHANNEL_UPDATE` of a server channel: Discord sends
/// hidden channels this way too, and an update would hide a revealed one again.
pub fn reveal_channel_event(app: &App, channel: &mut Value) -> bool {
    let Some(guild_id) = snowflake(&channel["guild_id"]) else { return false };
    let Some(viewer) = viewer(app, guild_id) else { return false };
    let changed = reveal_channel(channel, &viewer);
    if changed {
        revealed(app);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_asks_for_full_servers_only_when_needed() {
        let app = App::for_tests();
        let text =
            json!({ "op": 2, "d": { "token": "x", "client_state": { "guild_versions": { "10": 5 } } } }).to_string();
        assert!(identify(&app, &text).is_none());
        app.update_cfg(|c| c.mods.show_hidden_channels = true);
        let out: Value = serde_json::from_str(&identify(&app, &text).unwrap()).unwrap();
        assert_eq!(out["d"]["client_state"]["guild_versions"], json!({}));
        assert_eq!(out["d"]["token"], "x");
        assert!(identify(&app, r#"{"op":3,"d":{}}"#).is_none());
    }

    #[test]
    fn sees_through_overwrites() {
        let everyone_view = VIEW_CHANNEL;
        let channel = json!({ "permission_overwrites": [{ "id": "10", "type": 0, "allow": "0", "deny": VIEW_CHANNEL.to_string() }] });
        assert!(!can_view(&channel, 10, 1, &[], everyone_view));
        let with_role = json!({ "permission_overwrites": [
            { "id": "10", "type": 0, "allow": "0", "deny": VIEW_CHANNEL.to_string() },
            { "id": "20", "type": 0, "allow": VIEW_CHANNEL.to_string(), "deny": "0" }
        ] });
        assert!(can_view(&with_role, 10, 1, &[20], everyone_view));
        assert!(!can_view(&with_role, 10, 1, &[30], everyone_view));
        assert!(can_view(&channel, 10, 1, &[], ADMINISTRATOR));
    }

    #[test]
    fn hidden_channels_get_a_lock() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.show_hidden_channels = true);
        app.session.lock().unwrap().self_id = Some(1);
        let mut guild = json!({ "id": "10", "channels": [
            { "id": "11", "name": "general", "permission_overwrites": [] },
            { "id": "12", "name": "staff", "permission_overwrites": [{ "id": "10", "type": 0, "allow": "0", "deny": VIEW_CHANNEL.to_string() }] }
        ] });
        // Without roles known, @everyone has no permission: the role list is empty.
        app.session
            .lock()
            .unwrap()
            .guilds
            .by_id
            .entry(10)
            .or_default()
            .roles
            .insert(10, crate::plugins::guilds::Role { name: "@everyone".into(), permissions: VIEW_CHANNEL });
        assert!(reveal_channels(&app, &mut guild));
        assert_eq!(guild["channels"][0]["name"], "general");
        assert_eq!(guild["channels"][1]["name"], "🔒 staff");
        assert_eq!(guild["channels"][1]["permission_overwrites"][0]["deny"], "0");
    }
    fn obfuscated(id: &str, guild: &str) -> Value {
        json!({ "id": id, "type": 0, "name": "___hidden___", "flags": OBFUSCATED, "parent_id": "5", "position": 3,
                "permission_overwrites": [{ "id": guild, "type": 0, "allow": "0", "deny": VIEW_CHANNEL.to_string() }] })
    }

    #[test]
    fn channels_discord_hid_are_shown_even_without_roles() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.show_hidden_channels = true);
        app.session.lock().unwrap().self_id = Some(1);
        // Roles of server 20 unknown: only what Discord hid is revealed.
        let mut guild = json!({ "id": "20", "channels": [
            { "id": "21", "name": "general", "flags": 0, "permission_overwrites": [] },
            obfuscated("22", "20"),
        ] });
        assert!(reveal_channels(&app, &mut guild));
        assert_eq!(guild["channels"][0]["name"], "general");
        let hidden = &guild["channels"][1];
        assert_eq!(hidden["name"], "🔒 hidden");
        assert_eq!(hidden["flags"], 0);
        assert_eq!(hidden["parent_id"], "5");
        assert_eq!(hidden["permission_overwrites"][0]["deny"], "0");
        assert_eq!(hidden["permission_overwrites"][0]["allow"], VIEW_CHANNEL.to_string());
        // Twice: unchanged.
        let again = guild.clone();
        reveal_channels(&app, &mut guild);
        assert_eq!(guild, again);
    }

    #[test]
    fn channel_events_are_revealed_too() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(1);
        let mut event = obfuscated("22", "20");
        event["guild_id"] = json!("20");
        assert!(!reveal_channel_event(&app, &mut event.clone()), "mod off");
        app.update_cfg(|c| c.mods.show_hidden_channels = true);
        assert!(reveal_channel_event(&app, &mut event));
        assert_eq!(event["name"], "🔒 hidden");
        // A DM has no server: untouched. Neither is a server you own.
        let mut dm = json!({ "id": "30", "type": 1, "name": "___hidden___", "flags": OBFUSCATED });
        assert!(!reveal_channel_event(&app, &mut dm));
        app.session.lock().unwrap().guilds.by_id.entry(20).or_default().owner_id = Some(1);
        let mut mine = obfuscated("23", "20");
        mine["guild_id"] = json!("20");
        assert!(!reveal_channel_event(&app, &mut mine));
        // Odd shapes do not crash.
        for mut odd in [
            json!({ "guild_id": "20" }),
            json!({ "guild_id": "21", "name": "___hidden___", "flags": "x", "permission_overwrites": {} }),
            json!({ "guild_id": "21", "name": 5, "flags": OBFUSCATED, "permission_overwrites": [5, null] }),
        ] {
            reveal_channel_event(&app, &mut odd);
        }
    }

    #[test]
    fn turned_off_after_revealing_asks_for_full_servers_once() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.show_hidden_channels = true);
        app.session.lock().unwrap().self_id = Some(1);
        let mut guild = json!({ "id": "20", "channels": [obfuscated("22", "20")] });
        assert!(reveal_channels(&app, &mut guild));
        app.update_cfg(|c| c.mods.show_hidden_channels = false);
        let text =
            json!({ "op": 2, "d": { "token": "x", "client_state": { "guild_versions": { "20": 5 } } } }).to_string();
        let out: Value = serde_json::from_str(&identify(&app, &text).unwrap()).unwrap();
        assert_eq!(out["d"]["client_state"]["guild_versions"], json!({}));
        assert!(identify(&app, &text).is_none(), "only once");
    }
}
