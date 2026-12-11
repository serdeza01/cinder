//! Mods that go further against Discord's rules than the others (off by
//! default, warned about in the settings), like their Vencord versions:
//!
//! - Show hidden channels: channels you cannot see are listed with 🔒 (their
//!   messages stay out of reach: Discord does not send them);
//! - Experiments: Phoenix is told your account belongs to Discord's staff,
//!   which may show its experiments and developer options.

use serde_json::{json, Value};

use crate::state::App;
use crate::util::snowflake;

const VIEW_CHANNEL: u64 = 1 << 10;
const ADMINISTRATOR: u64 = 1 << 3;
const STAFF: u64 = 1;
const LOCK: &str = "🔒 ";

/// Identify (op 2): with hidden channels on, Phoenix's server cache versions
/// are dropped, so that Discord sends every server in full (a partial READY
/// has no channels to reveal).
pub fn identify(app: &App, text: &str) -> Option<String> {
    if !app.cfg().mods.show_hidden_channels || !text.contains("\"op\":2") {
        return None;
    }
    let mut v: Value = serde_json::from_str(text).ok()?;
    if v["op"] != 2 {
        return None;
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

/// Lists a server's hidden channels with 🔒. Returns whether any changed.
pub fn reveal_channels(app: &App, guild: &mut Value) -> bool {
    if !app.cfg().mods.show_hidden_channels {
        return false;
    }
    let Some(guild_id) = snowflake(&guild["id"]) else { return false };
    let (me, base, my_roles, owner) = {
        let s = app.session.lock().unwrap();
        let Some(me) = s.self_id else { return false };
        let my_roles = s.actions.my_roles_in(guild_id);
        let base = crate::plugins::actions::base_permissions(&s.guilds, guild_id, &my_roles);
        let owner = s.guilds.by_id.get(&guild_id).and_then(|g| g.owner_id) == Some(me);
        (me, base, my_roles, owner)
    };
    if owner {
        return false;
    }
    let mut changed = false;
    for channel in guild.get_mut("channels").and_then(Value::as_array_mut).into_iter().flatten() {
        if can_view(channel, guild_id, me, &my_roles, base) {
            continue;
        }
        if let Some(list) = channel.get_mut("permission_overwrites").and_then(Value::as_array_mut) {
            for o in list.iter_mut() {
                let deny = num(&o["deny"]);
                if deny & VIEW_CHANNEL != 0 {
                    o["deny"] = json!((deny & !VIEW_CHANNEL).to_string());
                }
            }
            match list.iter_mut().find(|o| snowflake(&o["id"]) == Some(guild_id)) {
                Some(everyone) => everyone["allow"] = json!((num(&everyone["allow"]) | VIEW_CHANNEL).to_string()),
                None => list.push(
                    json!({ "id": guild_id.to_string(), "type": 0, "allow": VIEW_CHANNEL.to_string(), "deny": "0" }),
                ),
            }
        }
        if let Some(name) = channel["name"].as_str().filter(|n| !n.starts_with(LOCK)) {
            channel["name"] = json!(format!("{LOCK}{name}"));
        }
        changed = true;
    }
    if changed {
        app.health.acted("hidden-channels");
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
}
