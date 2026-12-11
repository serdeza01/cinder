//! Plugins : ils agissent sur les événements du gateway et sur certaines
//! réponses de l'API, jamais sur le binaire de Phoenix.

pub mod message_logger;
pub mod mutual_groups;
pub mod silent_typing;

use std::borrow::Cow;
use std::sync::Arc;

use anyhow::Result;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, warn};

use crate::state::App;

#[derive(Deserialize)]
struct Head<'a> {
    op: u8,
    #[serde(borrow, default)]
    t: Option<Cow<'a, str>>,
}

enum Action {
    Pass,
    Modified,
    Replace(Vec<Value>),
}

/// Traite un payload JSON reçu de Discord. Renvoie les payloads à transmettre
/// à Phoenix (le payload d'origine en cas d'erreur, pour ne jamais rien casser).
pub fn on_gateway_payload(app: &Arc<App>, raw: Vec<u8>) -> Vec<Vec<u8>> {
    match process(app, &raw) {
        Ok(Some(out)) => out,
        Ok(None) => vec![raw],
        Err(e) => {
            warn!("plugin gateway : {e:#}");
            vec![raw]
        }
    }
}

fn process(app: &Arc<App>, raw: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
    let head: Head = serde_json::from_slice(raw)?;
    if head.op != 0 {
        return Ok(None);
    }
    let Some(t) = head.t else { return Ok(None) };
    if app.verbose {
        debug!(target: "cinder::gateway", "← {t}");
    }
    match t.as_ref() {
        "READY" => {
            mutual_groups::on_ready(app, raw)?;
            Ok(None)
        }
        // Événement propre au protocole de Phoenix : on journalise sa structure
        // (sans les valeurs) pour savoir s'il transporte des suppressions.
        "DELETED_ENTITY_IDS" if app.verbose => {
            let v: Value = serde_json::from_slice(raw)?;
            debug!(target: "cinder::gateway", "DELETED_ENTITY_IDS : {}", crate::util::shape(&v["d"], 3));
            Ok(None)
        }
        "MESSAGE_CREATE" | "MESSAGE_UPDATE" | "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK" | "CHANNEL_CREATE"
        | "CHANNEL_UPDATE" | "CHANNEL_DELETE" | "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE" => {
            let mut v: Value = serde_json::from_slice(raw)?;
            Ok(match dispatch(app, t.as_ref(), &mut v)? {
                Action::Pass => None,
                Action::Modified => Some(vec![serde_json::to_vec(&v)?]),
                Action::Replace(events) => Some(
                    events
                        .iter()
                        .map(serde_json::to_vec)
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            })
        }
        _ => Ok(None),
    }
}

fn dispatch(app: &Arc<App>, t: &str, v: &mut Value) -> Result<Action> {
    let seq = v.get("s").cloned().unwrap_or(Value::Null);
    let Some(d) = v.get_mut("d") else { return Ok(Action::Pass) };
    match t {
        "MESSAGE_CREATE" => {
            message_logger::on_create(app, d)?;
            Ok(Action::Pass)
        }
        "MESSAGE_UPDATE" => Ok(if message_logger::on_update(app, d)? { Action::Modified } else { Action::Pass }),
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
        _ => {
            mutual_groups::on_channel_event(app, t, d);
            Ok(Action::Pass)
        }
    }
}

fn dispatch_event(t: &str, seq: &Value, d: Value) -> Value {
    json!({ "op": 0, "t": t, "s": seq, "d": d })
}
