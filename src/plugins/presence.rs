//! Indicateur d'appareil (PC / mobile / web), façon PlatformIndicators.
//!
//! Phoenix n'a pas d'emplacement pour une icône à côté du pseudo : on ajoute
//! donc l'appareil au début du statut personnalisé, qui s'affiche dans la liste
//! des MP, la liste des membres et le profil. Les présences d'origine sont
//! gardées pour pouvoir les renvoyer (typing dans la liste des MP).

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::state::{App, Session};
use crate::util::snowflake;

const CUSTOM_STATUS: u64 = 4;

/// Icônes des appareils connectés, dans l'ordre PC, mobile, web, console.
pub fn platform_icons(client_status: &Value) -> String {
    let mut icons = String::new();
    for (key, icon) in [("desktop", "💻"), ("mobile", "📱"), ("web", "🌐"), ("embedded", "🎮")] {
        if client_status
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| s != "offline" && s != "invisible")
        {
            icons.push_str(icon);
        }
    }
    icons
}

pub fn presence_user_id(p: &Value) -> Option<u64> {
    snowflake(&p["user"]["id"]).or_else(|| snowflake(&p["user_id"]))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// Ajoute « ✍️ écrit… » et/ou les icônes d'appareil devant le statut personnalisé.
pub fn decorate(p: &mut Value, typing: bool, platforms: bool) -> bool {
    let status = p["status"].as_str().unwrap_or("offline");
    let icons = if platforms && status != "offline" && status != "invisible" {
        platform_icons(&p["client_status"])
    } else {
        String::new()
    };
    let mut prefix = String::new();
    if typing {
        prefix.push_str("✍️ écrit…");
    }
    if !icons.is_empty() {
        if !prefix.is_empty() {
            prefix.push(' ');
        }
        prefix.push_str(&icons);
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

/// Est-ce que `user` écrit en ce moment dans un MP (pas un groupe) ?
pub fn is_typing_in_dm(s: &Session, user: u64) -> bool {
    s.typing
        .iter()
        .any(|(channel, users)| !s.group_dms.contains_key(channel) && users.contains_key(&user))
}

/// Parcourt un événement, mémorise et décore toutes les présences qu'il contient.
/// Renvoie le nombre de présences modifiées.
pub fn decorate_all(app: &App, v: &mut Value) -> usize {
    let platforms = app.cfg.platform_indicators.enabled;
    let mut s = app.session.lock().unwrap();
    walk(&mut s, v, platforms)
}

fn walk(s: &mut Session, v: &mut Value, platforms: bool) -> usize {
    let is_presence = v.as_object().is_some_and(|o| {
        o.get("client_status").is_some_and(Value::is_object) && o.get("status").is_some_and(Value::is_string)
    });
    if is_presence {
        let Some(uid) = presence_user_id(v) else { return 0 };
        if Some(uid) == s.self_id {
            return 0;
        }
        s.presences.insert(uid, v.clone());
        let typing = is_typing_in_dm(s, uid);
        return usize::from(decorate(v, typing, platforms));
    }
    match v {
        Value::Object(obj) => obj.values_mut().map(|c| walk(s, c, platforms)).sum(),
        Value::Array(list) => list.iter_mut().map(|c| walk(s, c, platforms)).sum(),
        _ => 0,
    }
}

/// Présence à envoyer à Phoenix pour `user` (pour afficher ou retirer « écrit… »).
pub fn presence_event(app: &App, user: u64) -> Value {
    let s = app.session.lock().unwrap();
    let typing = is_typing_in_dm(&s, user);
    let mut p = match s.presences.get(&user) {
        Some(known) => json!({
            "user": {"id": user.to_string()},
            "status": known.get("status").cloned().unwrap_or_else(|| json!("online")),
            "client_status": known.get("client_status").cloned().unwrap_or_else(|| json!({})),
            "activities": known.get("activities").cloned().unwrap_or_else(|| json!([])),
        }),
        None => json!({
            "user": {"id": user.to_string()},
            "status": if typing { "online" } else { "offline" },
            "client_status": {},
            "activities": [],
        }),
    };
    decorate(&mut p, typing, app.cfg.platform_indicators.enabled);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_device_to_custom_status() {
        let mut p = json!({
            "user": {"id": "2"}, "status": "online",
            "client_status": {"mobile": "online", "desktop": "idle"},
            "activities": [{"type": 4, "name": "Custom Status", "state": "Robux shop in bio"}]
        });
        assert!(decorate(&mut p, false, true));
        assert_eq!(p["activities"][0]["state"], "💻📱 Robux shop in bio");
    }

    #[test]
    fn creates_custom_status_when_missing() {
        let mut p = json!({"user": {"id": "2"}, "status": "dnd", "client_status": {"web": "dnd"}, "activities": [{"type": 0, "name": "Jeu"}]});
        assert!(decorate(&mut p, true, true));
        assert_eq!(p["activities"][0]["type"], 4);
        assert_eq!(p["activities"][0]["state"], "✍️ écrit… 🌐");
        assert_eq!(p["activities"][1]["name"], "Jeu");
    }

    #[test]
    fn offline_users_are_left_alone() {
        let mut p = json!({"user": {"id": "2"}, "status": "offline", "client_status": {}, "activities": []});
        assert!(!decorate(&mut p, false, true));
    }

    #[test]
    fn walks_nested_presences() {
        let app = App::for_tests();
        app.session.lock().unwrap().self_id = Some(1);
        let mut ev = json!({
            "merged_presences": {
                "friends": [{"user_id": "2", "status": "online", "client_status": {"desktop": "online"}, "activities": []}],
                "guilds": [[{"user_id": "1", "status": "online", "client_status": {"desktop": "online"}, "activities": []}]]
            }
        });
        assert_eq!(decorate_all(&app, &mut ev), 1);
        assert_eq!(ev["merged_presences"]["friends"][0]["activities"][0]["state"], "💻");
        assert!(app.session.lock().unwrap().presences.contains_key(&2));
    }
}
