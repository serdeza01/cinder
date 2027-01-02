//! Mutual group DMs.
//!
//! The group list comes from `READY` (or from the API, see below) and the
//! `CHANNEL_*` events. When Phoenix loads a profile (`GET /users/{id}/profile`),
//! the groups you share with that person are added at the end of their bio, as
//! clickable channel mentions.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::Result;
use http::{header, HeaderMap};
use serde::Deserialize;
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::config::MutualGroupsFormat;
use crate::plugins::{presence, typing};
use crate::state::{App, GroupDm, Session};
use crate::util::snowflake;

#[derive(Deserialize)]
struct ReadyEnvelope {
    d: ReadyData,
}

#[derive(Deserialize)]
struct ReadyData {
    user: Value,
    #[serde(default)]
    private_channels: Vec<PrivateChannel>,
    #[serde(default)]
    users: Vec<UserLite>,
}

#[derive(Deserialize)]
struct PrivateChannel {
    id: String,
    #[serde(rename = "type")]
    kind: u8,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    recipient_ids: Vec<String>,
    #[serde(default)]
    recipients: Vec<UserLite>,
    #[serde(default)]
    is_message_request: Option<bool>,
    #[serde(default)]
    is_spam: Option<bool>,
}

#[derive(Deserialize)]
struct UserLite {
    id: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    global_name: Option<String>,
}

impl UserLite {
    fn display(&self) -> Option<String> {
        self.global_name.clone().or_else(|| self.username.clone())
    }
}

const DM: u8 = 1;
const GROUP_DM: u8 = 3;

/// `READY`: account identity, private channels and group DMs.
///
/// Phoenix keeps its channels in a local cache: its `READY` may contain no
/// private channel at all. The list is then loaded through the API
/// (see [`maybe_refresh_private_channels`]).
pub fn on_ready(app: &App, raw: &[u8]) -> Result<()> {
    let ready: ReadyEnvelope = serde_json::from_slice(raw)?;
    let d = ready.d;
    app.channels_loaded.store(false, Ordering::Relaxed);
    let mut s = app.session.lock().unwrap();
    let self_id = snowflake(&d.user["id"]);
    if s.self_id != self_id {
        *s = Session::default();
    }
    s.self_id = self_id;
    s.self_user = Some(d.user);
    for u in &d.users {
        if let (Ok(id), Some(name)) = (u.id.parse(), u.display()) {
            s.users.insert(id, name);
        }
    }
    if d.private_channels.is_empty() {
        info!("session ready (private channels are cached by Phoenix, loading them through the API)");
        return Ok(());
    }
    s.private_channels.clear();
    s.group_dms.clear();
    s.dm_requests.clear();
    for c in d.private_channels {
        let Ok(id) = c.id.parse::<u64>() else { continue };
        if c.kind != DM && c.kind != GROUP_DM {
            continue;
        }
        s.private_channels.insert(id);
        if c.is_message_request == Some(true) || c.is_spam == Some(true) {
            s.dm_requests.insert(id);
        }
        if c.kind == DM {
            let user = c.recipient_ids.first().or_else(|| c.recipients.first().map(|u| &u.id));
            if let Some(user) = user.and_then(|u| u.parse().ok()) {
                s.dm_recipients.insert(id, user);
            }
        }
        if c.kind == GROUP_DM {
            let mut recipients: HashSet<u64> = c.recipient_ids.iter().filter_map(|r| r.parse().ok()).collect();
            for u in &c.recipients {
                if let Ok(uid) = u.id.parse() {
                    recipients.insert(uid);
                    if let Some(name) = u.display() {
                        s.users.entry(uid).or_insert(name);
                    }
                }
            }
            s.group_dms.insert(id, GroupDm { name: c.name, recipients, raw: None });
        }
    }
    info!("session ready: {} private channel(s), {} group DM(s)", s.private_channels.len(), s.group_dms.len());
    app.channels_loaded.store(true, Ordering::Relaxed);
    Ok(())
}

fn remember_user(s: &mut Session, user: &Value) -> Option<u64> {
    let id = snowflake(&user["id"])?;
    let name = user["global_name"].as_str().or_else(|| user["username"].as_str());
    if let Some(name) = name {
        s.users.insert(id, name.to_string());
    }
    Some(id)
}

/// Adds or updates a private channel (channel object from the API or the gateway).
fn upsert_private_channel(s: &mut Session, d: &Value) {
    let Some(id) = snowflake(&d["id"]) else { return };
    let kind = d["type"].as_u64().unwrap_or(0) as u8;
    if kind != DM && kind != GROUP_DM {
        return;
    }
    s.private_channels.insert(id);
    if d["is_message_request"] == true || d["is_spam"] == true {
        s.dm_requests.insert(id);
    } else {
        s.dm_requests.remove(&id);
    }
    if let Some(last) = snowflake(&d["last_message_id"]) {
        s.actions.note_last_message(id, last);
    }
    if kind == DM {
        let recipient = snowflake(&d["recipients"][0]["id"]).or_else(|| snowflake(&d["recipient_ids"][0]));
        if let Some(uid) = recipient {
            remember_user(s, &d["recipients"][0]);
            s.dm_recipients.insert(id, uid);
        }
    }
    if kind == GROUP_DM {
        let mut recipients: HashSet<u64> =
            d["recipient_ids"].as_array().map(|a| a.iter().filter_map(snowflake).collect()).unwrap_or_default();
        if let Some(list) = d["recipients"].as_array() {
            for u in list {
                if let Some(uid) = remember_user(s, u) {
                    recipients.insert(uid);
                }
            }
        }
        let name = d["name"].as_str().map(str::to_string);
        // Full object kept for the temporary rename (typing). `recipient_ids`
        // is added when missing, to cover both of Discord's formats.
        let mut raw = d.clone();
        if raw.get("recipient_ids").is_none() && !recipients.is_empty() {
            raw["recipient_ids"] = Value::Array(recipients.iter().map(|r| Value::String(r.to_string())).collect());
        }
        let entry = s.group_dms.entry(id).or_default();
        entry.name = name;
        entry.raw = Some(raw);
        if !recipients.is_empty() {
            entry.recipients = recipients;
        }
    }
}

/// Replaces the private channel list with the `GET /users/@me/channels` response.
pub fn load_private_channels(app: &App, channels: &[Value]) {
    let mut s = app.session.lock().unwrap();
    s.private_channels.clear();
    s.group_dms.clear();
    s.dm_recipients.clear();
    for c in channels {
        upsert_private_channel(&mut s, c);
    }
    info!("private channels loaded: {} ({} group DM(s))", s.private_channels.len(), s.group_dms.len());
    drop(s);
    presence::remember_recipients(app, channels);
    presence::sync_names(app);
    typing::restore_renamed_groups(app);
}

/// Loads the private channels with the headers of a Phoenix request, once per
/// session. The token stays in memory and is only sent to discord.com, like
/// Phoenix's own requests.
pub fn maybe_refresh_private_channels(app: &Arc<App>, headers: &HeaderMap) {
    if app.channels_loaded.load(Ordering::Relaxed) || !headers.contains_key(header::AUTHORIZATION) {
        return;
    }
    if app.channels_fetching.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut copied = HeaderMap::new();
    for name in [
        "authorization",
        "user-agent",
        "x-super-properties",
        "x-discord-locale",
        "x-discord-timezone",
        "accept-language",
    ] {
        if let Some(v) = headers.get(name) {
            copied.insert(header::HeaderName::from_static(name), v.clone());
        }
    }
    let app = app.clone();
    tokio::spawn(async move {
        let result = async {
            let resp = app.http.get("https://discord.com/api/v9/users/@me/channels").headers(copied).send().await?;
            if !resp.status().is_success() {
                anyhow::bail!("HTTP {}", resp.status());
            }
            let channels: Vec<Value> = serde_json::from_slice(&resp.bytes().await?)?;
            load_private_channels(&app, &channels);
            anyhow::Ok(())
        }
        .await;
        match result {
            Ok(()) => app.channels_loaded.store(true, Ordering::Relaxed),
            Err(e) => warn!("loading private channels: {e:#}"),
        }
        app.channels_fetching.store(false, Ordering::Release);
    });
}

/// `CHANNEL_CREATE`, `CHANNEL_UPDATE`, `CHANNEL_DELETE`, `CHANNEL_RECIPIENT_*`.
pub fn on_channel_event(app: &App, t: &str, d: &Value) {
    let mut s = app.session.lock().unwrap();
    match t {
        "CHANNEL_CREATE" | "CHANNEL_UPDATE" => upsert_private_channel(&mut s, d),
        "CHANNEL_DELETE" => {
            if let Some(id) = snowflake(&d["id"]) {
                s.private_channels.remove(&id);
                s.group_dms.remove(&id);
                s.dm_recipients.remove(&id);
                s.dm_requests.remove(&id);
            }
        }
        "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE" => {
            let Some(channel) = snowflake(&d["channel_id"]) else { return };
            let Some(uid) = remember_user(&mut s, &d["user"]) else { return };
            if let Some(group) = s.group_dms.get_mut(&channel) {
                if t == "CHANNEL_RECIPIENT_ADD" {
                    group.recipients.insert(uid);
                } else {
                    group.recipients.remove(&uid);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn group_label(s: &Session, g: &GroupDm) -> String {
    if let Some(name) = g.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        return name.to_string();
    }
    let mut names: Vec<String> = g
        .recipients
        .iter()
        .filter(|id| Some(**id) != s.self_id)
        .map(|id| s.users.get(id).cloned().unwrap_or_else(|| "?".to_string()))
        .collect();
    names.sort();
    let extra = names.len().saturating_sub(3);
    names.truncate(3);
    let mut label = names.join(", ");
    if extra > 0 {
        label.push_str(&format!(" +{extra}"));
    }
    if label.is_empty() {
        label = "Unnamed group".to_string();
    }
    label
}

/// Group DMs (id, name) you share with `user_id`, sorted by name.
pub fn groups_with(app: &App, user_id: u64) -> Vec<(u64, String)> {
    let s = app.session.lock().unwrap();
    if s.self_id == Some(user_id) {
        return Vec::new();
    }
    let mut out: Vec<(u64, String)> = s
        .group_dms
        .iter()
        .filter(|(_, g)| g.recipients.contains(&user_id))
        .map(|(id, g)| (*id, group_label(&s, g)))
        .collect();
    out.sort_by_key(|(_, n)| n.to_lowercase());
    out
}

/// Text added to the bio: one group per line, clickable depending on the format.
fn group_entry(id: u64, name: &str, format: MutualGroupsFormat) -> String {
    match format {
        MutualGroupsFormat::Mentions => format!("<#{id}>"),
        MutualGroupsFormat::Links => format!("[{name}](https://discord.com/channels/@me/{id})"),
        MutualGroupsFormat::Text => format!("• {name}"),
    }
}

/// Text added to the bio: the first groups one per line, the others hidden in
/// a spoiler that expands on click.
fn bio_block(groups: &[(u64, String)], format: MutualGroupsFormat, max_listed: usize) -> String {
    let mut block = format!("👥 **Mutual groups ({})**", groups.len());
    let shown = if max_listed == 0 { groups.len() } else { max_listed.min(groups.len()) };
    for (id, name) in &groups[..shown] {
        block.push('\n');
        block.push_str(&group_entry(*id, name, format));
    }
    if shown < groups.len() {
        let rest: Vec<String> = groups[shown..].iter().map(|(id, name)| group_entry(*id, name, format)).collect();
        block.push_str(&format!("\n-# {} more, click to show:\n||{}||", groups.len() - shown, rest.join(" • ")));
    }
    block
}

/// Every mutual group with `user_id`, for the `!cinder groups` command.
pub fn groups_message(app: &App, user_id: u64) -> String {
    let groups = groups_with(app, user_id);
    let name = app.session.lock().unwrap().users.get(&user_id).cloned().unwrap_or_else(|| format!("<@{user_id}>"));
    if groups.is_empty() {
        return format!("👥 You have no group DM in common with {name}.");
    }
    let mut text = format!("👥 **{} group DM(s) in common with {name}**", groups.len());
    for (id, _) in &groups {
        text.push('\n');
        text.push_str(&format!("<#{id}>"));
    }
    text
}

/// Adds the mutual groups at the end of the profile bio.
pub fn patch_profile(app: &App, user_id: u64, body: &[u8]) -> Result<Option<Vec<u8>>> {
    let cfg = app.cfg();
    if !cfg.mutual_groups.enabled {
        return Ok(None);
    }
    let groups = groups_with(app, user_id);
    let mut v: Value = serde_json::from_slice(body)?;
    if app.verbose {
        debug!("profile {user_id}: shape {}", crate::util::shape(&v, 2));
    }
    if groups.is_empty() {
        debug!(
            "profile {user_id}: no mutual group ({} group DM(s) known)",
            app.session.lock().unwrap().group_dms.len()
        );
        return Ok(None);
    }
    let block = bio_block(&groups, cfg.mutual_groups.format, cfg.mutual_groups.max_listed);

    let mut patched = append_bio(v.get_mut("user_profile"), &block);
    if v["user"]["bio"].is_string() {
        patched |= append_bio(v.get_mut("user"), &block);
    }
    if v["guild_member_profile"]["bio"].as_str().is_some_and(|b| !b.is_empty()) {
        patched |= append_bio(v.get_mut("guild_member_profile"), &block);
    }
    if !patched {
        debug!("profile {user_id} has no bio field to change");
        return Ok(None);
    }
    debug!("profile {user_id}: {} mutual group(s)", groups.len());
    app.health.acted("groups");
    Ok(Some(serde_json::to_vec(&v)?))
}

/// Only adds text to an existing object, to keep the structure Phoenix expects.
pub fn append_bio(target: Option<&mut Value>, block: &str) -> bool {
    let Some(Value::Object(obj)) = target else { return false };
    let new_bio = match obj.get("bio") {
        Some(Value::String(bio)) if !bio.trim().is_empty() => format!("{bio}\n\n{block}"),
        Some(Value::String(_)) | Some(Value::Null) | None => block.to_string(),
        Some(_) => return false,
    };
    obj.insert("bio".to_string(), Value::String(new_bio));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(app: &App, user: u64) -> Vec<String> {
        groups_with(app, user).into_iter().map(|(_, n)| n).collect()
    }

    fn ready() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "op": 0, "t": "READY", "s": 1,
            "d": {
                "user": {"id": "1", "username": "me"},
                "users": [
                    {"id": "2", "username": "alice", "global_name": "Alice"},
                    {"id": "3", "username": "bob", "global_name": null},
                    {"id": "4", "username": "carl"}
                ],
                "private_channels": [
                    {"id": "10", "type": 1, "recipient_ids": ["2"]},
                    {"id": "20", "type": 3, "name": "The squad", "recipient_ids": ["2", "3"]},
                    {"id": "30", "type": 3, "name": null, "recipient_ids": ["2", "4"]},
                    {"id": "40", "type": 3, "name": "", "recipient_ids": ["3"]}
                ],
                "guilds": [{"id": "99", "name": "huge server"}]
            }
        }))
        .unwrap()
    }

    #[test]
    fn lists_groups_in_common() {
        let app = App::for_tests();
        on_ready(&app, &ready()).unwrap();
        assert_eq!(app.self_id(), Some(1));
        assert!(app.is_private_channel(10));
        assert_eq!(names(&app, 2), vec!["Alice, carl", "The squad"]);
        assert_eq!(names(&app, 4), vec!["Alice, carl"]);
        assert!(groups_with(&app, 1).is_empty());

        on_channel_event(&app, "CHANNEL_RECIPIENT_REMOVE", &json!({"channel_id": "20", "user": {"id": "2"}}));
        assert_eq!(names(&app, 2), vec!["Alice, carl"]);
        on_channel_event(
            &app,
            "CHANNEL_CREATE",
            &json!({"id": "50", "type": 3, "name": "New", "recipients": [{"id": "2", "username": "alice"}]}),
        );
        assert_eq!(groups_with(&app, 2).len(), 2);
        on_channel_event(&app, "CHANNEL_DELETE", &json!({"id": "50", "type": 3}));
        assert_eq!(groups_with(&app, 2).len(), 1);
    }

    #[test]
    fn loads_channels_from_api_when_ready_has_none() {
        let app = App::for_tests();
        let ready = serde_json::to_vec(&json!({"op": 0, "t": "READY", "s": 1, "d": {"user": {"id": "1"}}})).unwrap();
        on_ready(&app, &ready).unwrap();
        assert_eq!(app.self_id(), Some(1));
        assert!(!app.channels_loaded.load(Ordering::Relaxed));
        load_private_channels(
            &app,
            &[
                json!({"id": "20", "type": 3, "name": "Squad", "recipients": [{"id": "2", "username": "alice"}]}),
                json!({"id": "10", "type": 1, "recipients": [{"id": "2", "username": "alice"}]}),
            ],
        );
        assert_eq!(names(&app, 2), vec!["Squad"]);
        assert!(app.is_private_channel(10));
    }

    #[test]
    fn appends_to_profile_bio() {
        let app = App::for_tests();
        on_ready(&app, &ready()).unwrap();
        let body = serde_json::to_vec(&json!({
            "user": {"id": "3", "username": "bob", "bio": "hi"},
            "user_profile": {"bio": "hi", "accent_color": null},
            "mutual_guilds": []
        }))
        .unwrap();
        let out: Value = serde_json::from_slice(&patch_profile(&app, 3, &body).unwrap().unwrap()).unwrap();
        assert_eq!(out["user_profile"]["bio"], "hi\n\n👥 **Mutual groups (2)**\n<#40>\n<#20>");
        assert_eq!(out["user"]["bio"], out["user_profile"]["bio"]);
        assert!(out["user_profile"]["accent_color"].is_null());

        // No mutual group: response untouched.
        let body = serde_json::to_vec(&json!({"user": {"id": "7"}, "user_profile": {"bio": ""}})).unwrap();
        assert!(patch_profile(&app, 7, &body).unwrap().is_none());
    }

    #[test]
    fn long_lists_are_cut() {
        let groups: Vec<(u64, String)> = (0..45).map(|i| (i, format!("g{i}"))).collect();
        let block = bio_block(&groups, MutualGroupsFormat::Mentions, 10);
        assert_eq!(block.lines().count(), 13);
        assert!(block.contains("-# 35 more, click to show:\n||<#10> • <#11>"));
        assert!(block.ends_with("<#44>||"));
    }
}
