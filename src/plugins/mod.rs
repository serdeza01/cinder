//! Plugins : ils agissent sur les événements du gateway et sur certaines
//! réponses de l'API, jamais sur le binaire de Phoenix.

pub mod commands;
pub mod message_logger;
pub mod mutual_groups;
pub mod presence;
pub mod silent_typing;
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

/// Résultat du traitement d'un payload reçu de Discord.
pub struct Outcome {
    /// Payloads à transmettre à Phoenix (l'original en cas d'erreur).
    pub payloads: Vec<Vec<u8>>,
    pub seq: Option<u64>,
    /// READY ou RESUMED : la session est prête, on peut injecter des événements.
    pub session_ready: bool,
}

pub fn on_gateway_payload(app: &Arc<App>, raw: Vec<u8>) -> Outcome {
    let head: Head = match serde_json::from_slice(&raw) {
        Ok(h) => h,
        Err(e) => {
            warn!("payload gateway illisible : {e}");
            return Outcome { payloads: vec![raw], seq: None, session_ready: false };
        }
    };
    let seq = head.s;
    let t = head.t.as_deref().map(str::to_string);
    let session_ready = head.op == 0 && matches!(t.as_deref(), Some("READY" | "RESUMED"));
    let payloads = match (head.op, t.as_deref()) {
        (0, Some(t)) => match process(app, t, &raw) {
            Ok(Some(out)) => out,
            Ok(None) => vec![raw],
            Err(e) => {
                warn!("plugin gateway ({t}) : {e:#}");
                vec![raw]
            }
        },
        _ => vec![raw],
    };
    Outcome { payloads, seq, session_ready }
}

/// Événements dont la structure est journalisée en mode verbeux (sans les valeurs).
const SHAPE_LOGGED: &[&str] = &["TYPING_START", "PRESENCE_UPDATE", "DELETED_ENTITY_IDS"];

fn process(app: &Arc<App>, t: &str, raw: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
    if app.verbose {
        debug!(target: "cinder::gateway", "← {t}");
    }
    match t {
        "READY" => {
            mutual_groups::on_ready(app, raw)?;
            return Ok(None);
        }
        "MESSAGE_CREATE" | "MESSAGE_UPDATE" | "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK" | "CHANNEL_CREATE"
        | "CHANNEL_UPDATE" | "CHANNEL_DELETE" | "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE"
        | "TYPING_START" | "PRESENCE_UPDATE" | "READY_SUPPLEMENTAL" | "GUILD_MEMBER_LIST_UPDATE"
        | "GUILD_MEMBERS_CHUNK" | "DELETED_ENTITY_IDS" => {}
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
            typing::on_message_create(app, d);
            // Enregistré tel quel d'abord, décoré ensuite.
            message_logger::on_create(app, d)?;
            Ok(if presence::decorate_message_author(app, d) { Action::Modified } else { Action::Pass })
        }
        "MESSAGE_UPDATE" => {
            let content = message_logger::on_update(app, d)?;
            let author = presence::decorate_message_author(app, d);
            Ok(if content || author { Action::Modified } else { Action::Pass })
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
            let mut events: Vec<Value> = kept
                .into_iter()
                .map(|m| dispatch_event("MESSAGE_UPDATE", &seq, m))
                .collect();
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
            let changed = presence::decorate_all(app, d) > 0;
            if t == "READY_SUPPLEMENTAL" {
                // Les présences sont connues : on renvoie les noms avec leurs icônes.
                presence::sync_names(app);
            }
            Ok(if changed { Action::Modified } else { Action::Pass })
        }
        "DELETED_ENTITY_IDS" => Ok(Action::Pass),
        _ => {
            mutual_groups::on_channel_event(app, t, d);
            Ok(Action::Pass)
        }
    }
}

fn dispatch_event(t: &str, seq: &Value, d: Value) -> Value {
    json!({ "op": 0, "t": t, "s": seq, "d": d })
}
