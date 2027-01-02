//! DM groups: your private chats sorted into your own groups (friends, work…),
//! like PinDMs in Vencord.
//!
//! The list itself is drawn by the layer over Discord (see [`crate::overlay`]),
//! over Phoenix's own DM list. This module keeps the groups (`dm-groups.json`:
//! names, colours and channel ids, never messages) and describes the chats:
//! who they are with, their status, what is unread. Groups only exist in
//! cinder: nothing about them is sent to Discord.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{bail, Context, Result};
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::warn;

use crate::plugins::{mutual_groups, presence};
use crate::state::{App, Session};
use crate::{discord_api, launcher};

const FILE: &str = "dm-groups.json";
const MAX_GROUPS: usize = 50;
const MAX_NAME: usize = 40;
/// The pictures of a group DM without an icon.
const MAX_FACES: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: u32,
    pub name: String,
    /// `#rrggbb`, or none for Discord's own grey.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub collapsed: bool,
    /// Private channels, in the order you put them.
    #[serde(default)]
    pub channels: Vec<u64>,
}

/// A change made in the list. Channel ids are texts: they are too big for
/// JavaScript's numbers.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Edit {
    /// A new group at the end, with a first chat or not.
    Create {
        name: String,
        #[serde(default)]
        channel: Option<String>,
    },
    Rename {
        group: u32,
        name: String,
    },
    Color {
        group: u32,
        #[serde(default)]
        color: Option<String>,
    },
    Collapse {
        group: u32,
        on: bool,
    },
    /// The chats of the group go back to the other chats.
    Delete {
        group: u32,
    },
    /// Puts a group at another place.
    Move {
        group: u32,
        index: usize,
    },
    /// Puts a chat in a group (at a place, or at the end), or in none.
    Place {
        channel: String,
        #[serde(default)]
        group: Option<u32>,
        #[serde(default)]
        index: Option<usize>,
    },
}

fn clean_name(name: &str) -> Result<String> {
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NAME).collect();
    if name.is_empty() {
        bail!("a group needs a name");
    }
    Ok(name)
}

fn clean_color(color: Option<&str>) -> Result<Option<String>> {
    let Some(color) = color.filter(|c| !c.is_empty()) else { return Ok(None) };
    let hex = color.strip_prefix('#').unwrap_or_default();
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("not a colour: {color}");
    }
    Ok(Some(color.to_ascii_lowercase()))
}

fn find(groups: &mut [Group], id: u32) -> Result<&mut Group> {
    groups.iter_mut().find(|g| g.id == id).context("this group no longer exists")
}

/// Applies one change. A chat is never in two groups.
fn apply(groups: &mut Vec<Group>, edit: &Edit) -> Result<()> {
    match edit {
        Edit::Create { name, channel } => {
            let name = clean_name(name)?;
            if groups.len() >= MAX_GROUPS {
                bail!("there are already {MAX_GROUPS} groups");
            }
            let channel = channel.as_deref().map(|c| c.parse::<u64>().context("not a chat")).transpose()?;
            for g in groups.iter_mut() {
                g.channels.retain(|c| Some(*c) != channel);
            }
            let id = groups.iter().map(|g| g.id).max().unwrap_or(0) + 1;
            groups.push(Group { id, name, color: None, collapsed: false, channels: channel.into_iter().collect() });
        }
        Edit::Rename { group, name } => find(groups, *group)?.name = clean_name(name)?,
        Edit::Color { group, color } => find(groups, *group)?.color = clean_color(color.as_deref())?,
        Edit::Collapse { group, on } => find(groups, *group)?.collapsed = *on,
        Edit::Delete { group } => {
            find(groups, *group)?;
            groups.retain(|g| g.id != *group);
        }
        Edit::Move { group, index } => {
            let from = groups.iter().position(|g| g.id == *group).context("this group no longer exists")?;
            let g = groups.remove(from);
            groups.insert((*index).min(groups.len()), g);
        }
        Edit::Place { channel, group, index } => {
            let channel: u64 = channel.parse().context("not a chat")?;
            if let Some(id) = group {
                find(groups, *id)?;
            }
            for g in groups.iter_mut() {
                g.channels.retain(|c| *c != channel);
            }
            if let Some(id) = group {
                let list = &mut find(groups, *id)?.channels;
                list.insert(index.unwrap_or(list.len()).min(list.len()), channel);
            }
        }
    }
    Ok(())
}

pub struct DmGroups {
    file: PathBuf,
    groups: Mutex<Vec<Group>>,
}

impl DmGroups {
    pub fn load(root: &Path) -> Self {
        let file = root.join(FILE);
        let groups = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                // Kept aside: the next change would overwrite it.
                warn!("{FILE} cannot be read ({e}): kept as {FILE}.bad");
                let _ = std::fs::rename(&file, file.with_extension("json.bad"));
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        DmGroups { file, groups: Mutex::new(groups) }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Group>> {
        self.groups.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list(&self) -> Vec<Group> {
        self.lock().clone()
    }

    /// Applies a change and saves it. Nothing changes when it is refused or
    /// cannot be saved.
    pub fn edit(&self, edit: &Edit) -> Result<()> {
        let mut groups = self.lock();
        let mut new = groups.clone();
        apply(&mut new, edit)?;
        if new != *groups {
            // Written aside first: a crash while writing keeps the old file.
            let part = self.file.with_extension("json.part");
            std::fs::write(&part, serde_json::to_vec_pretty(&new)?)
                .and_then(|()| std::fs::rename(&part, &self.file))
                .with_context(|| format!("saving {FILE}"))?;
            *groups = new;
        }
        Ok(())
    }
}

fn picture(user: u64, hash: Option<&str>) -> String {
    match hash.filter(|h| !h.is_empty()) {
        Some(hash) => format!("https://cdn.discordapp.com/avatars/{user}/{hash}.webp?size=64"),
        None => format!("https://cdn.discordapp.com/embed/avatars/{}.png", (user >> 22) % 6),
    }
}

fn picture_of(s: &Session, user: u64) -> String {
    picture(user, s.users_full.get(&user).and_then(|u| u["avatar"].as_str()))
}

/// What someone is doing, as Discord's list says it: their custom status,
/// else their activity.
fn doing(presence: &Value) -> Option<String> {
    let activities = presence["activities"].as_array()?;
    let custom = activities.iter().find(|a| a["type"] == 4);
    if let Some(a) = custom {
        let emoji = a["emoji"]["name"].as_str().filter(|_| a["emoji"]["id"].is_null()).unwrap_or_default();
        let text = format!("{emoji} {}", a["state"].as_str().unwrap_or_default()).trim().to_string();
        if !text.is_empty() {
            return Some(text);
        }
    }
    activities.iter().find_map(|a| {
        let name = a["name"].as_str().filter(|n| !n.is_empty())?;
        let verb = match a["type"].as_u64()? {
            0 => "Playing",
            1 => "Streaming",
            2 => "Listening to",
            3 => "Watching",
            5 => "Competing in",
            _ => return None,
        };
        Some(format!("{verb} {name}"))
    })
}

fn chat(app: &App, s: &Session, id: u64) -> Option<Value> {
    let cfg = app.cfg();
    let now = std::time::Instant::now();
    let typing = s.typing.get(&id).is_some_and(|users| users.values().any(|until| *until > now));
    let mut out = json!({
        "id": id.to_string(),
        "unread": s.actions.unread_in(id),
        // As text: sorted here, never read as a number by the page.
        "last": s.actions.last_message_in(id).unwrap_or(id).to_string(),
        "typing": typing,
    });
    if let Some(group) = s.group_dms.get(&id) {
        let others: Vec<u64> = {
            let mut others: Vec<u64> = group.recipients.iter().copied().filter(|u| Some(*u) != s.self_id).collect();
            others.sort_unstable();
            others
        };
        // The name cinder knows, not the one renamed while someone types.
        out["kind"] = json!("group");
        out["name"] = json!(mutual_groups::group_label(s, group));
        out["members"] = json!(others.len() + 1);
        match group.raw.as_ref().and_then(|r| r["icon"].as_str()).filter(|h| !h.is_empty()) {
            Some(hash) => {
                out["pictures"] = json!([format!("https://cdn.discordapp.com/channel-icons/{id}/{hash}.webp?size=64")])
            }
            None => {
                out["pictures"] = others.iter().take(MAX_FACES).map(|u| picture_of(s, *u)).collect::<Vec<_>>().into()
            }
        }
        return Some(out);
    }
    let user = *s.dm_recipients.get(&id)?;
    let known = s.users_full.get(&user);
    let name = presence::local_nickname(&cfg, user)
        .or_else(|| {
            let known = known?;
            known["global_name"].as_str().or_else(|| known["username"].as_str()).map(str::to_string)
        })
        .or_else(|| s.users.get(&user).cloned())
        .unwrap_or_else(|| "Unknown user".into());
    out["kind"] = json!("dm");
    out["user"] = json!(user.to_string());
    out["name"] = json!(name);
    out["pictures"] = json!([picture_of(s, user)]);
    out["bot"] = json!(known.is_some_and(|u| u["bot"] == true));
    let status = s.presences.get(&user);
    out["status"] = json!(status.and_then(|p| p["status"].as_str()).unwrap_or("offline"));
    if let Some(p) = status {
        out["doing"] = json!(doing(p));
        if cfg.platform_indicators.enabled {
            out["devices"] = json!(presence::presence_icons(p));
        }
    }
    Some(out)
}

/// Everything the list shows: the groups, and every open chat (most recent
/// first). Message requests are left to Discord's own page.
pub fn view(app: &App) -> Value {
    let groups = app.dm_groups.list();
    let s = app.session.lock().unwrap();
    let mut ids: Vec<u64> = s.private_channels.iter().copied().filter(|c| !s.dm_requests.contains(c)).collect();
    ids.sort_unstable_by_key(|c| std::cmp::Reverse((s.actions.last_message_in(*c).unwrap_or(*c), *c)));
    let chats: Vec<Value> = ids.iter().filter_map(|c| chat(app, &s, *c)).collect();
    drop(s);
    let shown: HashSet<&str> = chats.iter().filter_map(|c| c["id"].as_str()).collect();
    let groups: Vec<Value> = groups
        .iter()
        .map(|g| {
            let channels: Vec<String> =
                g.channels.iter().map(u64::to_string).filter(|c| shown.contains(c.as_str())).collect();
            json!({ "id": g.id, "name": g.name, "color": g.color, "collapsed": g.collapsed, "channels": channels })
        })
        .collect();
    json!({
        "ready": app.channels_loaded.load(std::sync::atomic::Ordering::Relaxed),
        "groups": groups,
        "chats": chats,
    })
}

/// What can be done with a chat from the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Act {
    Open,
    Profile,
    Read,
    Close,
    /// Discord's friends page (no chat).
    Friends,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActOn {
    pub act: Act,
    #[serde(default)]
    pub channel: String,
}

/// Opens a link in Discord, without holding up the other calls.
async fn go(app: &Arc<App>, link: String) -> Result<()> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let cfg = app.cfg();
        launcher::open_link(&cfg.launcher, cfg.proxy.port, &link)
    })
    .await?
}

pub async fn act(app: &Arc<App>, what: &ActOn) -> Result<()> {
    if what.act == Act::Friends {
        return go(app, "discord://-/channels/@me".into()).await;
    }
    let channel: u64 = what.channel.parse().context("not a chat")?;
    let (known, recipient, last) = {
        let s = app.session.lock().unwrap();
        (
            s.private_channels.contains(&channel),
            s.dm_recipients.get(&channel).copied().filter(|_| !s.group_dms.contains_key(&channel)),
            s.actions.last_message_in(channel),
        )
    };
    if !known {
        bail!("this chat is no longer open");
    }
    match what.act {
        Act::Friends => {}
        Act::Open => {
            go(app, format!("discord://-/channels/@me/{channel}")).await?;
            app.health.acted("dm-groups");
        }
        Act::Profile => {
            let user = recipient.context("only people have a profile")?;
            go(app, format!("discord://-/users/{user}")).await?;
        }
        Act::Read => {
            let Some(last) = last else { return Ok(()) };
            let path = format!("/channels/{channel}/messages/{last}/ack");
            discord_api::call(app, Method::POST, &path, Some(&json!({ "token": null }))).await?;
            app.session.lock().unwrap().actions.mark_read(channel, last);
        }
        Act::Close => {
            // On a group DM, the same request would leave the group.
            recipient.context("a group is left from Discord itself")?;
            discord_api::call(app, Method::DELETE, &format!("/channels/{channel}"), None).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(groups: &mut Vec<Group>, v: Value) -> Result<()> {
        apply(groups, &serde_json::from_value(v).unwrap())
    }

    #[test]
    fn groups_are_made_filled_and_sorted() {
        let mut g = Vec::new();
        edit(&mut g, json!({ "op": "create", "name": "  Close   friends " })).unwrap();
        edit(&mut g, json!({ "op": "create", "name": "Work", "channel": "20" })).unwrap();
        assert_eq!((g[0].name.as_str(), g[1].channels.as_slice()), ("Close friends", &[20][..]));
        for c in ["10", "11", "12"] {
            edit(&mut g, json!({ "op": "place", "channel": c, "group": 1 })).unwrap();
        }
        // Reordered inside its group, then moved to another one: never in two.
        edit(&mut g, json!({ "op": "place", "channel": "12", "group": 1, "index": 0 })).unwrap();
        assert_eq!(g[0].channels, [12, 10, 11]);
        edit(&mut g, json!({ "op": "place", "channel": "10", "group": 2, "index": 99 })).unwrap();
        assert_eq!((g[0].channels.clone(), g[1].channels.clone()), (vec![12, 11], vec![20, 10]));
        // Out of every group.
        edit(&mut g, json!({ "op": "place", "channel": "12" })).unwrap();
        assert_eq!(g[0].channels, [11]);
        // A group made from a chat takes it from its group.
        edit(&mut g, json!({ "op": "create", "name": "New", "channel": "11" })).unwrap();
        assert!(g[0].channels.is_empty());
        edit(&mut g, json!({ "op": "move", "group": 3, "index": 0 })).unwrap();
        assert_eq!(g.iter().map(|g| g.id).collect::<Vec<_>>(), [3, 1, 2]);
        edit(&mut g, json!({ "op": "delete", "group": 1 })).unwrap();
        edit(&mut g, json!({ "op": "collapse", "group": 2, "on": true })).unwrap();
        edit(&mut g, json!({ "op": "color", "group": 2, "color": "#F26B3A" })).unwrap();
        assert_eq!((g[1].collapsed, g[1].color.as_deref()), (true, Some("#f26b3a")));
        edit(&mut g, json!({ "op": "color", "group": 2 })).unwrap();
        assert_eq!(g[1].color, None);
    }

    #[test]
    fn bad_changes_are_refused_and_change_nothing() {
        let app = App::for_tests();
        let make = |v: Value| serde_json::from_value::<Edit>(v).unwrap();
        app.dm_groups.edit(&make(json!({ "op": "create", "name": "Friends", "channel": "10" }))).unwrap();
        let before = app.dm_groups.list();
        for bad in [
            json!({ "op": "create", "name": "   " }),
            json!({ "op": "create", "name": "x", "channel": "abc" }),
            json!({ "op": "rename", "group": 9, "name": "x" }),
            json!({ "op": "color", "group": 1, "color": "red;}" }),
            json!({ "op": "place", "channel": "10", "group": 9 }),
            json!({ "op": "delete", "group": 9 }),
        ] {
            assert!(app.dm_groups.edit(&make(bad.clone())).is_err(), "{bad}");
        }
        assert_eq!(app.dm_groups.list(), before);
        // Kept in the file, and a broken file is put aside.
        assert_eq!(DmGroups::load(&app.paths.root).list(), before);
        std::fs::write(app.paths.root.join(FILE), "{oops").unwrap();
        assert!(DmGroups::load(&app.paths.root).list().is_empty());
        assert!(app.paths.root.join("dm-groups.json.bad").exists());
    }

    fn with_chats() -> Arc<App> {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(1);
        let alex = json!({ "id": "2", "username": "alex", "global_name": "Alex", "avatar": "abc" });
        mutual_groups::load_private_channels(
            &app,
            &[
                json!({ "id": "10", "type": 1, "last_message_id": "500", "recipients": [alex] }),
                json!({ "id": "11", "type": 1, "last_message_id": "900", "recipients": [{ "id": "3", "username": "sam" }] }),
                json!({ "id": "12", "type": 3, "last_message_id": "700", "name": "Trip", "icon": null,
                        "recipients": [alex, { "id": "3", "username": "sam" }] }),
                json!({ "id": "13", "type": 1, "last_message_id": "999", "is_message_request": true,
                        "recipients": [{ "id": "4", "username": "stranger" }] }),
            ],
        );
        app
    }

    #[test]
    fn the_view_describes_every_open_chat() {
        let app = with_chats();
        app.session.lock().unwrap().presences.insert(
            2,
            json!({ "status": "idle", "client_status": { "mobile": "idle" },
                    "activities": [{ "type": 0, "name": "Chess" }, { "type": 4, "state": "out", "emoji": { "name": "🌴" } }] }),
        );
        let place: Edit =
            serde_json::from_value(json!({ "op": "create", "name": "Friends", "channel": "10" })).unwrap();
        app.dm_groups.edit(&place).unwrap();
        // A chat that was closed since stays in the group, but is not shown.
        let closed: Edit = serde_json::from_value(json!({ "op": "place", "channel": "77", "group": 1 })).unwrap();
        app.dm_groups.edit(&closed).unwrap();
        let v = view(&app);
        let ids: Vec<&str> = v["chats"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["11", "12", "10"], "most recent first, without the message request");
        assert_eq!(v["groups"][0]["channels"], json!(["10"]));
        let alex = &v["chats"][2];
        assert_eq!(alex["name"], "Alex");
        assert_eq!(alex["status"], "idle");
        assert_eq!(alex["doing"], "🌴 out");
        assert_eq!(alex["pictures"][0], "https://cdn.discordapp.com/avatars/2/abc.webp?size=64");
        let trip = &v["chats"][1];
        assert_eq!((trip["name"].as_str(), trip["members"].as_u64()), (Some("Trip"), Some(3)));
        assert_eq!(trip["pictures"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn unread_messages_are_counted_until_read() {
        let app = with_chats();
        let unread = |id: &str| {
            view(&app)["chats"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap()["unread"].as_u64()
        };
        assert_eq!(unread("10"), Some(0));
        let message = |id: &str, author: &str| json!({ "id": id, "channel_id": "10", "author": { "id": author } });
        crate::plugins::actions::on_event(&app, "MESSAGE_CREATE", &message("1000", "2"));
        crate::plugins::actions::on_event(&app, "MESSAGE_CREATE", &message("1001", "2"));
        assert_eq!(unread("10"), Some(2));
        assert_eq!(view(&app)["chats"][0]["id"], "10", "it moved to the top");
        crate::plugins::actions::on_event(&app, "MESSAGE_ACK", &json!({ "channel_id": "10", "message_id": "1001" }));
        assert_eq!(unread("10"), Some(0));
        // Answering reads the chat too.
        crate::plugins::actions::on_event(&app, "MESSAGE_CREATE", &message("1002", "2"));
        crate::plugins::actions::on_event(&app, "MESSAGE_CREATE", &message("1003", "1"));
        assert_eq!(unread("10"), Some(0));
    }

    #[tokio::test]
    async fn a_group_dm_is_never_left_by_closing_it() {
        let app = with_chats();
        let close = |c: &str| ActOn { act: Act::Close, channel: c.into() };
        let e = act(&app, &close("12")).await.unwrap_err();
        assert!(format!("{e:#}").contains("left from Discord"), "{e:#}");
        let e = act(&app, &close("99")).await.unwrap_err();
        assert!(format!("{e:#}").contains("no longer open"), "{e:#}");
    }
}
