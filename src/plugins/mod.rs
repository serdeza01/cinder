//! Plugins act on gateway events and on some API responses, never on the
//! Phoenix binary.

pub mod actions;
pub mod clean_links;
pub mod commands;
pub mod discord_app;
pub mod dm_groups;
pub mod external;
pub mod filters;
pub mod guilds;
pub mod message_logger;
pub mod mutual_groups;
pub mod online;
pub mod outgoing;
pub mod presence;
pub mod received;
pub mod reminders;
pub mod rich_ui;
pub mod risky;
#[cfg(test)]
mod robustness;
pub mod silent_typing;
pub mod status;
pub mod typing;

use std::borrow::Cow;
use std::sync::Arc;

use anyhow::Result;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, warn};

use crate::state::App;
use crate::util::shape;

#[derive(Deserialize)]
struct Head<'a> {
    op: u8,
    #[serde(borrow, default)]
    t: Option<Cow<'a, str>>,
    #[serde(default)]
    s: Option<u64>,
}

enum Action {
    Pass,
    Modified,
    Replace(Vec<Value>),
}

/// Result of processing a payload received from Discord.
pub struct Outcome {
    /// Payloads to forward to Phoenix (the original one on error).
    pub payloads: Vec<Vec<u8>>,
    pub seq: Option<u64>,
    /// READY or RESUMED: the session is ready, events can be injected.
    pub session_ready: bool,
}

pub fn on_gateway_payload(app: &Arc<App>, raw: Vec<u8>) -> Outcome {
    let head: Head = match serde_json::from_slice(&raw) {
        Ok(h) => h,
        Err(e) => {
            warn!("unreadable gateway payload: {e}");
            return Outcome { payloads: vec![raw], seq: None, session_ready: false };
        }
    };
    let seq = head.s;
    let t = head.t.as_deref().map(str::to_string);
    let session_ready = head.op == 0 && matches!(t.as_deref(), Some("READY" | "RESUMED"));
    let payloads = match (head.op, t.as_deref()) {
        // Safe mode: nothing is read or changed.
        _ if app.safe.is_active() => vec![raw],
        // A crashing mod leaves the event as Discord sent it.
        (0, Some(t)) => match crate::safe_mode::guard(app, t, || process(app, t, &raw)) {
            Some(Ok(Some(out))) => out,
            Some(Ok(None)) | None => vec![raw],
            Some(Err(e)) => {
                warn!("gateway plugin ({t}): {e:#}");
                app.health.problem(t, false);
                vec![raw]
            }
        },
        _ => vec![raw],
    };
    Outcome { payloads, seq, session_ready }
}

/// Events whose shape is logged in verbose mode (never their values).
const SHAPE_LOGGED: &[&str] = &["TYPING_START", "PRESENCE_UPDATE", "DELETED_ENTITY_IDS"];

fn process(app: &Arc<App>, t: &str, raw: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
    if app.verbose {
        debug!(target: "cinder::gateway", "← {t}");
    }
    match t {
        "READY" => {
            mutual_groups::on_ready(app, raw)?;
            guilds::on_ready(app, raw)?;
            received::on_ready(app, raw)?;
            actions::on_ready(app, raw)?;
            online::on_ready(app);
            return patch_ready(app, raw);
        }
        "MESSAGE_CREATE"
        | "MESSAGE_UPDATE"
        | "MESSAGE_DELETE"
        | "MESSAGE_DELETE_BULK"
        | "CHANNEL_CREATE"
        | "CHANNEL_UPDATE"
        | "CHANNEL_DELETE"
        | "CHANNEL_RECIPIENT_ADD"
        | "CHANNEL_RECIPIENT_REMOVE"
        | "TYPING_START"
        | "PRESENCE_UPDATE"
        | "READY_SUPPLEMENTAL"
        | "GUILD_MEMBER_LIST_UPDATE"
        | "GUILD_MEMBERS_CHUNK"
        | "GUILD_CREATE"
        | "GUILD_UPDATE"
        | "GUILD_DELETE"
        | "GUILD_EMOJIS_UPDATE"
        | "GUILD_STICKERS_UPDATE"
        | "THREAD_CREATE"
        | "SESSIONS_REPLACE"
        | "RELATIONSHIP_ADD"
        | "RELATIONSHIP_REMOVE"
        | "VOICE_STATE_UPDATE"
        | "MESSAGE_ACK" => {}
        // Only read to log its shape.
        "DELETED_ENTITY_IDS" if app.verbose => {}
        _ => return Ok(None),
    }

    let mut v: Value = serde_json::from_slice(raw)?;
    if app.verbose && SHAPE_LOGGED.contains(&t) {
        debug!(target: "cinder::gateway", "{t} : {}", shape(&v["d"], 3));
    }
    Ok(match dispatch(app, t, &mut v)? {
        Action::Pass => None,
        Action::Modified => Some(vec![serde_json::to_vec(&v)?]),
        Action::Replace(events) => Some(events.iter().map(serde_json::to_vec).collect::<Result<Vec<_>, _>>()?),
    })
}

fn dispatch(app: &Arc<App>, t: &str, v: &mut Value) -> Result<Action> {
    let seq = v.get("s").cloned().unwrap_or(Value::Null);
    let Some(d) = v.get_mut("d") else { return Ok(Action::Pass) };
    match t {
        "MESSAGE_CREATE" => {
            guilds::on_event(app, t, d);
            actions::on_event(app, t, d);
            if received::should_drop(app, d) || filters::hides(app, d) {
                return Ok(Action::Replace(Vec::new()));
            }
            let adjusted = received::adjust_message(app, d);
            typing::on_message_create(app, d);
            received::observe_message(app, d);
            // Logged as is first, decorated afterwards.
            message_logger::on_create(app, d)?;
            let filtered = filters::apply(app, d, true);
            let decorated = presence::decorate_message_author(app, d) | external::dearrow(app, d);
            received::enrich_later(app, d);
            Ok(if adjusted || filtered || decorated { Action::Modified } else { Action::Pass })
        }
        "MESSAGE_UPDATE" => {
            if received::should_drop(app, d) || filters::hides(app, d) {
                return Ok(Action::Replace(Vec::new()));
            }
            let adjusted = received::adjust_message(app, d);
            let content = message_logger::on_update(app, d)?;
            let filtered = filters::apply(app, d, false);
            let author = presence::decorate_message_author(app, d) | external::dearrow(app, d);
            Ok(if adjusted || content || filtered || author { Action::Modified } else { Action::Pass })
        }
        "MESSAGE_DELETE" => Ok(match message_logger::on_delete(app, d)? {
            Some(msg) => Action::Replace(vec![dispatch_event("MESSAGE_UPDATE", &seq, msg)]),
            None => Action::Pass,
        }),
        "MESSAGE_DELETE_BULK" => {
            let (kept, remaining) = message_logger::on_delete_bulk(app, d)?;
            if kept.is_empty() {
                return Ok(Action::Pass);
            }
            let mut events: Vec<Value> = kept.into_iter().map(|m| dispatch_event("MESSAGE_UPDATE", &seq, m)).collect();
            if !remaining.is_empty() {
                let mut bulk = d.clone();
                bulk["ids"] = Value::Array(remaining);
                events.push(dispatch_event("MESSAGE_DELETE_BULK", &seq, bulk));
            }
            Ok(Action::Replace(events))
        }
        "TYPING_START" => {
            typing::on_typing_start(app, d);
            Ok(Action::Pass)
        }
        "PRESENCE_UPDATE" | "READY_SUPPLEMENTAL" | "GUILD_MEMBER_LIST_UPDATE" | "GUILD_MEMBERS_CHUNK" => {
            if t == "PRESENCE_UPDATE" {
                // Names before they get decorated.
                received::on_event(app, t, d);
                online::on_presence(app, d);
            }
            if t == "READY_SUPPLEMENTAL" {
                online::on_supplemental(app, d);
            }
            if t == "GUILD_MEMBER_LIST_UPDATE" || t == "GUILD_MEMBERS_CHUNK" {
                online::on_member_presences(app, d);
            }
            let changed = presence::decorate_all(app, d) > 0;
            if t == "READY_SUPPLEMENTAL" {
                // Presences are known: send the names with their icons.
                presence::sync_names(app);
            }
            Ok(if changed { Action::Modified } else { Action::Pass })
        }
        "DELETED_ENTITY_IDS" => Ok(Action::Pass),
        "SESSIONS_REPLACE" => {
            let mut activities: Vec<Value> = Vec::new();
            for session in d.as_array().into_iter().flatten() {
                for a in session["activities"].as_array().into_iter().flatten() {
                    if !activities.iter().any(|x| x["name"] == a["name"] && x["type"] == a["type"]) {
                        activities.push(a.clone());
                    }
                }
            }
            app.session.lock().unwrap().own_activities = activities;
            received::on_event(app, t, d);
            Ok(Action::Pass)
        }
        "GUILD_CREATE"
        | "GUILD_UPDATE"
        | "GUILD_DELETE"
        | "GUILD_EMOJIS_UPDATE"
        | "GUILD_STICKERS_UPDATE"
        | "THREAD_CREATE" => {
            actions::on_event(app, t, d);
            received::on_event(app, t, d);
            guilds::on_event(app, t, d);
            Ok(if t == "GUILD_CREATE" && risky::reveal_channels(app, d) { Action::Modified } else { Action::Pass })
        }
        "CHANNEL_CREATE" | "CHANNEL_UPDATE" => {
            received::on_event(app, t, d);
            guilds::on_event(app, t, d);
            mutual_groups::on_channel_event(app, t, d);
            Ok(if risky::reveal_channel_event(app, d) { Action::Modified } else { Action::Pass })
        }
        "RELATIONSHIP_ADD" | "RELATIONSHIP_REMOVE" | "VOICE_STATE_UPDATE" | "MESSAGE_ACK" => {
            actions::on_event(app, t, d);
            received::on_event(app, t, d);
            Ok(Action::Pass)
        }
        _ => {
            received::on_event(app, t, d);
            guilds::on_event(app, t, d);
            mutual_groups::on_channel_event(app, t, d);
            Ok(Action::Pass)
        }
    }
}

/// A payload Phoenix sends to the gateway, changed by the mods that need it
/// (identify for hidden channels, presence updates for the status mods).
pub fn from_phoenix(app: &App, text: &str) -> Option<String> {
    if app.safe.is_active() {
        return None;
    }
    crate::safe_mode::guard(app, "a payload from Discord Phoenix", || {
        risky::identify(app, text).or_else(|| status::from_phoenix(app, text))
    })
    .flatten()
}

/// After a crash (safe mode): locks the crashed code held work again.
pub fn clear_poison() {
    external::clear_poison();
    filters::clear_poison();
    outgoing::clear_poison();
    received::clear_poison();
}

/// READY changed by the mods that need it (Fake Nitro's picker, experiments,
/// hidden channels), parsed once for all of them.
fn patch_ready(app: &Arc<App>, raw: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
    let nitro = outgoing::wants_ready_patch(app);
    let risky = risky::wants_ready_patch(app);
    if !nitro && !risky {
        return Ok(None);
    }
    let mut v: Value = serde_json::from_slice(raw)?;
    let mut changed = false;
    if nitro && outgoing::patch_ready(&mut v) {
        app.health.acted("fake-nitro");
        changed = true;
    }
    if risky {
        changed |= risky::patch_ready(app, &mut v);
    }
    Ok(changed.then(|| serde_json::to_vec(&v).map(|b| vec![b])).transpose()?)
}

fn dispatch_event(t: &str, seq: &Value, d: Value) -> Value {
    json!({ "op": 0, "t": t, "s": seq, "d": d })
}
