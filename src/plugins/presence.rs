//! Names and device indicators.
//!
//! Device indicators (desktop / mobile / web / console), like PlatformIndicators.
//! Names can also get your local nickname for someone, their username, the
//! server owner's crown and the time left of a timeout.
//!
//! Phoenix has no spot for an icon: depending on the config, icons are added
//! right after the name (`global_name` of the user objects sent to Phoenix)
//! and/or at the start of the custom status.
//!
//! A clean copy (without icons) of presences and users is kept: when someone
//! switches device or goes offline, Phoenix gets their original name with the
//! right icons.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::Config;
use crate::state::{App, Session};
use crate::util::snowflake;

const CUSTOM_STATUS: u64 = 4;
/// Maximum number of presences sent at once on startup.
const SYNC_LIMIT: usize = 1500;

/// Icons of the connected devices: desktop, mobile, web, console.
pub fn platform_icons(client_status: &Value) -> String {
    let mut icons = String::new();
    for (key, icon) in [("desktop", "💻"), ("mobile", "📱"), ("web", "🌐"), ("embedded", "🎮")] {
        if client_status.get(key).and_then(Value::as_str).is_some_and(|s| s != "offline" && s != "invisible") {
            icons.push_str(icon);
        }
    }
    icons
}

/// Icons to show for a presence (empty when offline).
pub fn presence_icons(p: &Value) -> String {
    match p["status"].as_str().unwrap_or("offline") {
        "offline" | "invisible" => String::new(),
        _ => platform_icons(&p["client_status"]),
    }
}

fn icons_for(s: &Session, user: u64) -> String {
    s.presences.get(&user).map(presence_icons).unwrap_or_default()
}

pub fn presence_user_id(p: &Value) -> Option<u64> {
    snowflake(&p["user"]["id"]).or_else(|| snowflake(&p["user_id"]))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

/// Remembers a full user object (with `username`), as received.
fn remember_user(s: &mut Session, user: &Value) {
    if let (Some(id), true) = (snowflake(&user["id"]), user.get("username").is_some_and(Value::is_string)) {
        s.users_full.insert(id, user.clone());
    }
}

/// What is shown with someone's name.
#[derive(Debug, Default, PartialEq)]
pub struct Decor {
    /// Your local nickname for them, shown instead of their name.
    replace: Option<String>,
    /// Added after their name everywhere (with a leading space).
    suffix: String,
    /// Added after their name in the server at hand: `suffix` plus what is
    /// only true there (the owner's crown, a timeout). It goes on the server
    /// nickname only: Phoenix shows the user's name in DMs and other servers.
    server_suffix: String,
    /// The mods that added something (for the health page).
    mods: Vec<&'static str>,
}

impl Decor {
    fn is_empty(&self) -> bool {
        self.replace.is_none() && self.server_suffix.is_empty()
    }

    /// Nothing to change on the user's name itself.
    fn leaves_user_name(&self) -> bool {
        self.replace.is_none() && self.suffix.is_empty()
    }
}

/// Local nicknames from the settings (`user id: nickname`).
pub fn local_nickname(cfg: &Config, user: u64) -> Option<String> {
    if !cfg.mods.local_nicknames {
        return None;
    }
    cfg.local_names.names.iter().find_map(|line| {
        let (id, name) = line.split_once(':')?;
        (id.trim().parse::<u64>().ok()? == user).then(|| name.trim().to_string()).filter(|n| !n.is_empty())
    })
}

/// "2h", "15m" or "40s".
fn short_duration(secs: i64) -> String {
    match secs {
        s if s >= 86_400 => format!("{}d", s / 86_400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// Everything added to `uid`'s name, in this order: their username, the
/// crown, a timeout, device icons. `member` is their server member object;
/// the crown and the timeout only belong to the server `guild`.
fn decor_for(
    cfg: &Config,
    s: &Session,
    uid: u64,
    user: &Value,
    guild: Option<u64>,
    member: Option<&Value>,
    icons: &str,
) -> Decor {
    let replace = local_nickname(cfg, uid);
    // (text, only true in this server)
    let mut parts: Vec<(String, bool)> = Vec::new();
    let mut mods: Vec<&'static str> = Vec::new();
    if replace.is_some() {
        mods.push("nicknames");
    }
    if cfg.mods.show_usernames {
        let known = s.users_full.get(&uid);
        let username = user["username"].as_str().or_else(|| known.and_then(|u| u["username"].as_str()));
        if let Some(username) = username {
            let shown = replace
                .as_deref()
                .or_else(|| member.and_then(|m| m["nick"].as_str()).filter(|n| !n.is_empty()))
                .or_else(|| user["global_name"].as_str())
                .or_else(|| known.and_then(|u| u["global_name"].as_str()))
                .unwrap_or(username);
            if !shown.eq_ignore_ascii_case(username) {
                parts.push((format!("({username})"), false));
                mods.push("usernames");
            }
        }
    }
    if cfg.mods.owner_crown && guild.and_then(|g| s.guilds.by_id.get(&g)).and_then(|g| g.owner_id) == Some(uid) {
        parts.push(("👑".to_string(), true));
        mods.push("crown");
    }
    if cfg.mods.timeout_duration {
        let until = member
            .and_then(|m| m["communication_disabled_until"].as_str())
            .and_then(|t| time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok());
        if let Some(until) = until {
            let left = (until - time::OffsetDateTime::now_utc()).whole_seconds();
            if left > 0 {
                parts.push((format!("⏳{}", short_duration(left)), true));
                mods.push("timeouts");
            }
        }
    }
    if cfg.platform_indicators.on_name() && !icons.is_empty() {
        parts.push((icons.to_string(), false));
        mods.push("devices");
    }
    let joined = |server: bool| -> String {
        parts.iter().filter(|(_, here)| server || !here).map(|(text, _)| format!(" {text}")).collect()
    };
    Decor { replace, suffix: joined(false), server_suffix: joined(true), mods }
}

/// Does any mod change names?
fn names_decorated(cfg: &Config) -> bool {
    cfg.platform_indicators.on_name()
        || cfg.mods.show_usernames
        || cfg.mods.owner_crown
        || cfg.mods.timeout_duration
        || (cfg.mods.local_nicknames && !cfg.local_names.names.is_empty())
}

/// The name Phoenix shows for a user: `global_name`, or `username`.
fn display_name(user: &Value) -> Option<String> {
    user["global_name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| user["username"].as_str())
        .map(str::to_string)
}

/// Applies a decoration to the display name (`global_name`, or `username`),
/// without what only belongs to one server.
fn decorate_user_name(user: &mut Value, decor: &Decor) -> bool {
    if decor.leaves_user_name() {
        return false;
    }
    let Some(base) = display_name(user) else { return false };
    let Some(obj) = user.as_object_mut() else { return false };
    let name = decor.replace.clone().unwrap_or(base);
    obj.insert("global_name".into(), Value::String(format!("{name}{}", decor.suffix)));
    true
}

/// Same for the server nickname, with what only belongs to that server. A
/// member without a nickname gets their name as one to carry the crown or
/// the timeout. `user` is their user object, as received.
fn decorate_nick(member: &mut Value, user: &Value, decor: &Decor) -> bool {
    let nick = member["nick"].as_str().filter(|n| !n.is_empty()).map(str::to_string);
    let base = match nick {
        Some(nick) if !decor.is_empty() => nick,
        None if decor.server_suffix != decor.suffix => match display_name(user) {
            Some(name) => name,
            None => return false,
        },
        _ => return false,
    };
    let Some(obj) = member.as_object_mut() else { return false };
    let name = decor.replace.clone().unwrap_or(base);
    obj.insert("nick".into(), Value::String(format!("{name}{}", decor.server_suffix)));
    true
}

/// Adds "✍️ typing…" and/or the icons before the custom status.
pub fn decorate_status(p: &mut Value, typing: bool, icons: &str) -> bool {
    let mut prefix = String::new();
    if typing {
        prefix.push_str("✍️ typing…");
    }
    if !icons.is_empty() {
        if !prefix.is_empty() {
            prefix.push(' ');
        }
        prefix.push_str(icons);
    }
    if prefix.is_empty() {
        return false;
    }
    let Some(obj) = p.as_object_mut() else { return false };
    let activities = obj.entry("activities").or_insert_with(|| Value::Array(Vec::new()));
    let Some(list) = activities.as_array_mut() else { return false };

    if let Some(custom) = list.iter_mut().find(|a| a["type"].as_u64() == Some(CUSTOM_STATUS)) {
        let current = custom["state"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let state = match current {
            Some(text) => format!("{prefix} {text}"),
            None => prefix,
        };
        custom["state"] = Value::String(state);
    } else {
        list.insert(
            0,
            json!({
                "type": CUSTOM_STATUS,
                "name": "Custom Status",
                "id": "custom",
                "state": prefix,
                "emoji": null,
                "created_at": now_ms(),
            }),
        );
    }
    true
}

/// Is `user` currently typing in a DM (not a group DM)?
pub fn is_typing_in_dm(s: &Session, user: u64) -> bool {
    s.typing.iter().any(|(channel, users)| !s.group_dms.contains_key(channel) && users.contains_key(&user))
}

/// Decorates a presence (object with `status` and `client_status`).
fn handle_presence(s: &mut Session, cfg: &Config, p: &mut Value, guild: Option<u64>, acted: &mut Acted) -> bool {
    let Some(uid) = presence_user_id(p) else { return false };
    if Some(uid) == s.self_id {
        return false;
    }
    s.presences.insert(uid, p.clone());
    remember_user(s, &p["user"]);
    let icons = presence_icons(p);
    let mut changed = false;

    if names_decorated(cfg) && p.get("user").is_some_and(Value::is_object) {
        // Partial user object ({id}): complete it with the known copy so
        // that Phoenix also gets the name (with or without icons).
        if p["user"].get("username").is_none() {
            if let Some(full) = s.users_full.get(&uid) {
                p["user"] = full.clone();
                changed = true;
            }
        }
        let decor = decor_for(cfg, s, uid, &p["user"], guild, None, &icons);
        if decorate_user_name(&mut p["user"], &decor) {
            acted.extend(&decor.mods);
            changed = true;
        }
    }
    let typing = is_typing_in_dm(s, uid);
    let status_icons = if cfg.platform_indicators.on_status() { icons.as_str() } else { "" };
    if decorate_status(p, typing, status_icons) {
        acted.extend(status_mods(typing, status_icons));
        changed = true;
    }
    changed
}

/// Mods that act on names and statuses, seen while decorating an event.
type Acted = std::collections::BTreeSet<&'static str>;

/// The mods behind a status decoration.
fn status_mods(typing: bool, icons: &str) -> impl Iterator<Item = &'static str> {
    [typing.then_some("typing"), (!icons.is_empty()).then_some("devices")].into_iter().flatten()
}

fn is_presence(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.get("client_status").is_some_and(Value::is_object) && o.get("status").is_some_and(Value::is_string)
    })
}

fn is_member(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.get("user").is_some_and(|u| u.get("id").is_some()) && o.get("presence").is_some_and(Value::is_object)
    })
}

fn walk(s: &mut Session, cfg: &Config, v: &mut Value, guild: Option<u64>, acted: &mut Acted) -> usize {
    if is_presence(v) {
        return usize::from(handle_presence(s, cfg, v, guild, acted));
    }
    if is_member(v) {
        // Member list item: its presence first, then its name.
        remember_user(s, &v["user"]);
        let mut n = walk(s, cfg, &mut v["presence"], guild, acted);
        let Some(uid) = snowflake(&v["user"]["id"]) else { return n };
        if Some(uid) == s.self_id || !names_decorated(cfg) {
            return n;
        }
        let icons = icons_for(s, uid);
        let decor = decor_for(cfg, s, uid, &v["user"], guild, Some(&*v), &icons);
        let user = v["user"].clone();
        if decorate_nick(v, &user, &decor) {
            n += 1;
            acted.extend(&decor.mods);
        }
        if decorate_user_name(&mut v["user"], &decor) {
            n += 1;
            acted.extend(&decor.mods);
        }
        return n;
    }
    match v {
        Value::Object(obj) => obj.values_mut().map(|c| walk(s, cfg, c, guild, acted)).sum(),
        Value::Array(list) => list.iter_mut().map(|c| walk(s, cfg, c, guild, acted)).sum(),
        _ => 0,
    }
}

/// Walks an event, remembers and decorates every presence and member.
/// Returns the number of changed items.
pub fn decorate_all(app: &App, v: &mut Value) -> usize {
    let guild = snowflake(&v["guild_id"]);
    let mut acted = Acted::new();
    let changed = walk(&mut app.session.lock().unwrap(), &app.cfg(), v, guild, &mut acted);
    for id in acted {
        app.health.acted(id);
    }
    changed
}

/// Author of a message (and their server nickname): icons after the name.
pub fn decorate_message_author(app: &App, msg: &mut Value) -> bool {
    let cfg = app.cfg();
    if !names_decorated(&cfg) {
        return false;
    }
    let mut s = app.session.lock().unwrap();
    let Some(uid) = snowflake(&msg["author"]["id"]) else { return false };
    if Some(uid) == s.self_id {
        return false;
    }
    remember_user(&mut s, &msg["author"]);
    let icons = icons_for(&s, uid);
    let guild = snowflake(&msg["guild_id"]);
    let member = msg.get("member").filter(|m| m.is_object()).cloned();
    let decor = decor_for(&cfg, &s, uid, &msg["author"], guild, member.as_ref(), &icons);
    let mut changed = false;
    if msg["member"].is_object() {
        let author = msg["author"].clone();
        changed |= decorate_nick(&mut msg["member"], &author, &decor);
    }
    changed |= decorate_user_name(&mut msg["author"], &decor);
    if changed {
        for id in &decor.mods {
            app.health.acted(id);
        }
    }
    changed
}

/// Remembers the users of a private channel list (recipients).
pub fn remember_recipients(app: &App, channels: &[Value]) {
    let mut s = app.session.lock().unwrap();
    for c in channels {
        if let Some(list) = c["recipients"].as_array() {
            for u in list {
                remember_user(&mut s, u);
            }
        }
    }
}

/// Presence to send to Phoenix for `user` (name with icons, status, typing).
pub fn presence_event(app: &App, user: u64) -> Value {
    let cfg = app.cfg();
    let s = app.session.lock().unwrap();
    let typing = is_typing_in_dm(&s, user);
    let known = s.presences.get(&user);
    let user_obj = s.users_full.get(&user).cloned().unwrap_or_else(|| json!({"id": user.to_string()}));
    let mut p = match known {
        Some(known) => json!({
            "user": user_obj,
            "status": known.get("status").cloned().unwrap_or_else(|| json!("online")),
            "client_status": known.get("client_status").cloned().unwrap_or_else(|| json!({})),
            "activities": known.get("activities").cloned().unwrap_or_else(|| json!([])),
        }),
        None => json!({
            "user": user_obj,
            "status": if typing { "online" } else { "offline" },
            "client_status": {},
            "activities": [],
        }),
    };
    let icons = presence_icons(&p);
    let decor = decor_for(&cfg, &s, user, &p["user"], None, None, &icons);
    let mut acted = Acted::new();
    if decorate_user_name(&mut p["user"], &decor) {
        acted.extend(&decor.mods);
    }
    let status_icons = if cfg.platform_indicators.on_status() { icons.as_str() } else { "" };
    if decorate_status(&mut p, typing, status_icons) {
        acted.extend(status_mods(typing, status_icons));
    }
    drop(s);
    for id in acted {
        app.health.acted(id);
    }
    p
}

/// Sends Phoenix the presence (with the decorated name) of online people whose
/// user object is known: without this, the DM list would only get icons on
/// each person's next status change.
pub fn sync_names(app: &App) {
    if names_decorated(&app.cfg()) {
        push_names(app);
    }
}

/// After the device indicators are turned on or off from the tray menu: sends
/// every known online person again, with or without icons.
pub fn refresh_names(app: &App) {
    push_names(app);
}

fn push_names(app: &App) {
    if app.injector.lock().unwrap().is_none() {
        return;
    }
    let cfg = app.cfg();
    let users: Vec<u64> = {
        let s = app.session.lock().unwrap();
        let mut users: Vec<u64> = s
            .presences
            .iter()
            .filter(|(id, p)| {
                s.users_full.get(id).is_some_and(|u| {
                    !presence_icons(p).is_empty() || !decor_for(&cfg, &s, **id, u, None, None, "").is_empty()
                })
            })
            .map(|(id, _)| *id)
            .take(SYNC_LIMIT)
            .collect();
        // Local nicknames also apply to people who are offline.
        for line in &cfg.local_names.names {
            if let Some(id) = line.split_once(':').and_then(|(id, _)| id.trim().parse::<u64>().ok()) {
                if cfg.mods.local_nicknames && s.users_full.contains_key(&id) && !users.contains(&id) {
                    users.push(id);
                }
            }
        }
        users
    };
    for user in &users {
        app.inject("PRESENCE_UPDATE", presence_event(app, *user));
    }
    if !users.is_empty() {
        tracing::debug!("device indicators: {} name(s) updated", users.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PlatformStyle;

    fn cfg(style: PlatformStyle) -> Config {
        let mut c = Config::default();
        c.platform_indicators.enabled = true;
        c.platform_indicators.style = style;
        c.mods.timeout_duration = false;
        c
    }

    #[test]
    fn adds_device_after_name() {
        let mut s = Session::default();
        let mut p = json!({
            "user": {"id": "2", "username": "caca", "global_name": "Cacaplyn"},
            "status": "online", "client_status": {"mobile": "online"}, "activities": []
        });
        assert!(handle_presence(&mut s, &cfg(PlatformStyle::Name), &mut p, None, &mut Acted::new()));
        assert_eq!(p["user"]["global_name"], "Cacaplyn 📱");
        assert!(p["activities"].as_array().unwrap().is_empty());
        // The kept copy stays clean.
        assert_eq!(s.users_full[&2]["global_name"], "Cacaplyn");
    }

    #[test]
    fn partial_user_is_completed_and_cleaned_when_offline() {
        let mut s = Session::default();
        s.users_full.insert(2, json!({"id": "2", "username": "rick", "global_name": null}));
        let mut p = json!({"user": {"id": "2"}, "status": "offline", "client_status": {}, "activities": []});
        assert!(handle_presence(&mut s, &cfg(PlatformStyle::Name), &mut p, None, &mut Acted::new()));
        assert_eq!(p["user"]["username"], "rick");
        assert!(p["user"]["global_name"].is_null());

        let mut p = json!({"user": {"id": "2"}, "status": "dnd", "client_status": {"desktop": "dnd", "web": "dnd"}, "activities": []});
        handle_presence(&mut s, &cfg(PlatformStyle::Name), &mut p, None, &mut Acted::new());
        assert_eq!(p["user"]["global_name"], "rick 💻🌐");
    }

    #[test]
    fn status_style_uses_custom_status() {
        let mut s = Session::default();
        let mut p = json!({
            "user": {"id": "2"}, "status": "online",
            "client_status": {"mobile": "online", "desktop": "idle"},
            "activities": [{"type": 4, "name": "Custom Status", "state": "Robux shop in bio"}]
        });
        handle_presence(&mut s, &cfg(PlatformStyle::Status), &mut p, None, &mut Acted::new());
        assert_eq!(p["activities"][0]["state"], "💻📱 Robux shop in bio");
    }

    #[test]
    fn typing_creates_custom_status() {
        let mut p = json!({"user": {"id": "2"}, "status": "dnd", "client_status": {"web": "dnd"}, "activities": [{"type": 0, "name": "Game"}]});
        assert!(decorate_status(&mut p, true, ""));
        assert_eq!(p["activities"][0]["state"], "✍️ typing…");
        assert_eq!(p["activities"][1]["name"], "Game");
    }

    #[test]
    fn member_list_items_get_icons() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(1);
        let mut ev = json!({"ops": [{"op": "SYNC", "items": [
            {"member": {"nick": "The boss", "user": {"id": "2", "username": "bob", "global_name": "Bob"},
                        "presence": {"user": {"id": "2"}, "status": "online", "client_status": {"desktop": "online"}, "activities": []}}},
            {"member": {"nick": null, "user": {"id": "1", "username": "me"},
                        "presence": {"user": {"id": "1"}, "status": "online", "client_status": {"desktop": "online"}, "activities": []}}}
        ]}]});
        assert!(decorate_all(&app, &mut ev) > 0);
        let items = &ev["ops"][0]["items"];
        assert_eq!(items[0]["member"]["user"]["global_name"], "Bob 💻");
        assert_eq!(items[0]["member"]["nick"], "The boss 💻");
        assert_eq!(items[1]["member"]["user"]["username"], "me");
        assert!(items[1]["member"]["user"].get("global_name").is_none());
    }

    #[test]
    fn message_author_gets_icons() {
        let app = App::for_tests();
        app.session
            .lock()
            .unwrap()
            .presences
            .insert(2, json!({"user": {"id": "2"}, "status": "online", "client_status": {"mobile": "online"}}));
        let mut msg = json!({"author": {"id": "2", "username": "rick", "global_name": "Rick"}, "content": "yo"});
        assert!(decorate_message_author(&app, &mut msg));
        assert_eq!(msg["author"]["global_name"], "Rick 📱");
    }
    #[test]
    fn the_crown_stays_in_its_server() {
        let app = App::for_tests();
        app.update_cfg(|c| {
            c.mods.owner_crown = true;
            c.platform_indicators.enabled = true;
            c.platform_indicators.style = crate::config::PlatformStyle::Name;
        });
        {
            let mut s = app.session.lock().unwrap();
            s.self_id = Some(1);
            s.guilds.by_id.insert(10, crate::plugins::guilds::Guild { owner_id: Some(2), ..Default::default() });
        }
        let item = |nick: Value| {
            json!({"guild_id": "10", "ops": [{"op": "SYNC", "items": [
                {"member": {"nick": nick, "user": {"id": "2", "username": "ann", "global_name": "Ann"},
                            "presence": {"user": {"id": "2"}, "status": "online", "client_status": {"desktop": "online"}, "activities": []}}}
            ]}]})
        };
        // No nickname: their name becomes one, with the crown; the user's name has no crown.
        let mut ev = item(Value::Null);
        assert!(decorate_all(&app, &mut ev) > 0);
        let member = &ev["ops"][0]["items"][0]["member"];
        assert_eq!(member["nick"], "Ann 👑 💻");
        assert_eq!(member["user"]["global_name"], "Ann 💻");
        // A nickname keeps it.
        let mut ev = item(json!("Boss"));
        decorate_all(&app, &mut ev);
        assert_eq!(ev["ops"][0]["items"][0]["member"]["nick"], "Boss 👑 💻");

        // Their presence in that server, and in DMs: no crown.
        let mut s = app.session.lock().unwrap();
        let cfg = app.cfg();
        let mut p = json!({"user": {"id": "2", "username": "ann", "global_name": "Ann"}, "status": "online",
                           "client_status": {"desktop": "online"}, "activities": []});
        handle_presence(&mut s, &cfg, &mut p, Some(10), &mut Acted::new());
        assert_eq!(p["user"]["global_name"], "Ann 💻");
        drop(s);
        assert_eq!(presence_event(&app, 2)["user"]["global_name"], "Ann 💻");

        // Someone else in that server: nothing added to an empty nickname.
        let mut other = json!({"guild_id": "10", "author": {"id": "3", "username": "bo"}, "member": {"nick": null}, "content": "hi"});
        assert!(!decorate_message_author(&app, &mut other));
        assert!(other["member"]["nick"].is_null());
        // The owner's message: the crown on the member, not on the author.
        let mut msg = json!({"guild_id": "10", "author": {"id": "2", "username": "ann", "global_name": "Ann"}, "member": {"roles": []}, "content": "yo"});
        assert!(decorate_message_author(&app, &mut msg));
        assert_eq!(msg["member"]["nick"], "Ann 👑 💻");
        assert_eq!(msg["author"]["global_name"], "Ann 💻");
    }
}
