//! Online alerts: a notification when people you chose come online.
//!
//! Discord tells Phoenix about presences: your friends' when Discord has
//! loaded (READY_SUPPLEMENTAL), then each change (PRESENCE_UPDATE). cinder
//! watches the people listed in `[online_alerts] people` and notifies when
//! one goes from offline to online, idle or Do not disturb. Someone back
//! within five minutes (a reconnection) is not announced again, and nobody
//! more than once every ten minutes.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::Config;
use crate::plugins::presence::presence_user_id;
use crate::state::App;

/// Back within this long after going offline: a reconnection, not announced.
const RECONNECT: Duration = Duration::from_secs(5 * 60);
/// At most one notification per person in this long.
const COOLDOWN: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default)]
pub struct State {
    /// The presences Discord sent when it loaded are known: someone not in
    /// them is offline.
    baseline: bool,
    /// Last status of each watched person.
    status: HashMap<u64, String>,
    offline_since: HashMap<u64, Instant>,
    alerted: HashMap<u64, Instant>,
}

/// The user id at the start of a line of the list.
fn person_id(line: &str) -> Option<u64> {
    let digits: String = line.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|id| *id > 0)
}

/// The people you chose.
pub fn watched(cfg: &Config) -> HashSet<u64> {
    cfg.online_alerts.people.iter().filter_map(|l| person_id(l)).collect()
}

/// The name written after `#` on someone's line.
fn listed_name(cfg: &Config, id: u64) -> Option<String> {
    cfg.online_alerts.people.iter().find(|l| person_id(l) == Some(id)).and_then(|l| {
        let (_, name) = l.split_once('#')?;
        Some(name.trim().to_string()).filter(|n| !n.is_empty())
    })
}

/// A new session: presences start again.
pub fn on_ready(app: &App) {
    app.session.lock().unwrap().online = State::default();
}

/// Discord loaded: the presences of your friends (and of some server members).
pub fn on_supplemental(app: &App, d: &Value) {
    let watched = watched(&app.cfg());
    let mut s = app.session.lock().unwrap();
    let online = &mut s.online;
    online.baseline = true;
    let presences = &d["merged_presences"];
    let friends = presences["friends"].as_array().into_iter().flatten();
    let members = presences["guilds"].as_array().into_iter().flatten().flat_map(|g| g.as_array().into_iter().flatten());
    for p in friends.chain(members) {
        if let (Some(id), Some(status)) = (presence_user_id(p).filter(|id| watched.contains(id)), p["status"].as_str())
        {
            online.status.insert(id, status.to_string());
        }
    }
    for id in watched {
        online.status.entry(id).or_insert_with(|| "offline".into());
    }
}

/// Someone's presence changed.
pub fn on_presence(app: &App, d: &Value) {
    let Some(id) = presence_user_id(d) else { return };
    let Some(new) = d["status"].as_str() else { return };
    let cfg = app.cfg();
    if !watched(&cfg).contains(&id) {
        return;
    }
    let name = {
        let mut s = app.session.lock().unwrap();
        let dnd = crate::plugins::status::is_dnd(&s);
        let known = s.users_full.get(&id).and_then(|u| u["global_name"].as_str().or_else(|| u["username"].as_str()));
        let name = listed_name(&cfg, id)
            .or_else(|| {
                d["user"]["global_name"].as_str().or_else(|| d["user"]["username"].as_str()).map(str::to_string)
            })
            .or_else(|| known.map(str::to_string))
            .unwrap_or_else(|| "Someone".into());
        let o = &mut s.online;
        let now = Instant::now();
        let old = o.status.insert(id, new.to_string());
        if new == "offline" {
            o.offline_since.insert(id, now);
            return;
        }
        // Without the first presences, someone never seen may have been online all along.
        let came_online = match old.as_deref() {
            Some("offline") => true,
            None => o.baseline,
            Some(_) => false,
        };
        let reconnected = o.offline_since.get(&id).is_some_and(|t| now.duration_since(*t) < RECONNECT);
        let recent = o.alerted.get(&id).is_some_and(|t| now.duration_since(*t) < COOLDOWN);
        if !came_online || reconnected || recent || !cfg.mods.online_alerts || (cfg.online_alerts.quiet_in_dnd && dnd) {
            return;
        }
        o.alerted.insert(id, now);
        name
    };
    let state = match new {
        "idle" => " (idle)",
        "dnd" => " (do not disturb)",
        _ => "",
    };
    app.notify(&format!("🟢 {name} is online{state}"), &devices(&d["client_status"]));
    app.health.acted("online-alerts");
}

/// "On mobile 📱", "On desktop 💻 and web 🌐"…
fn devices(client_status: &Value) -> String {
    let names: Vec<&str> =
        [("desktop", "desktop 💻"), ("mobile", "mobile 📱"), ("web", "web 🌐"), ("embedded", "console 🎮")]
            .iter()
            .filter(|(key, _)| client_status.get(*key).and_then(Value::as_str).is_some_and(|s| s != "offline"))
            .map(|(_, name)| *name)
            .collect();
    match names.as_slice() {
        [] => "Discord".into(),
        [one] => format!("On {one}"),
        [first @ .., last] => format!("On {} and {last}", first.join(", ")),
    }
}

/// Starts or stops watching someone. Returns whether they are watched now.
pub fn toggle(app: &App, id: u64, name: &str) -> bool {
    let watching = watched(&app.cfg()).contains(&id);
    let name = name.replace(['\n', '#'], " ");
    crate::settings::update(app, |c| {
        c.online_alerts.people.retain(|l| person_id(l) != Some(id));
        if !watching {
            c.online_alerts.people.push(format!("{id}  # {}", name.trim()));
            c.mods.online_alerts = true;
        }
    });
    if !watching {
        // Their status now, so that only a change is announced.
        let mut s = app.session.lock().unwrap();
        let status = s.presences.get(&id).and_then(|p| p["status"].as_str()).unwrap_or("offline").to_string();
        s.online.status.insert(id, status);
    }
    !watching
}

/// Someone's name, for the answers in Discord.
pub fn name_of(app: &App, id: u64) -> String {
    if let Some(name) = listed_name(&app.cfg(), id) {
        return name;
    }
    let s = app.session.lock().unwrap();
    s.users_full
        .get(&id)
        .and_then(|u| u["global_name"].as_str().or_else(|| u["username"].as_str()))
        .map(str::to_string)
        .unwrap_or_else(|| "them".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ALEX: u64 = 42;

    fn app() -> std::sync::Arc<App> {
        let app = App::for_tests();
        crate::settings::update(&app, |c| {
            c.mods.online_alerts = true;
            c.online_alerts.people = vec![format!("{ALEX}  # Alex"), "not an id".into()];
        });
        app
    }

    fn presence(id: u64, status: &str) -> Value {
        json!({ "user": { "id": id.to_string() }, "status": status, "client_status": { "mobile": status } })
    }

    fn supplemental(app: &App, online: &[u64]) {
        let friends: Vec<Value> =
            online.iter().map(|id| json!({ "user_id": id.to_string(), "status": "online" })).collect();
        on_supplemental(app, &json!({ "merged_presences": { "friends": friends, "guilds": [[]] } }));
    }

    fn notices(app: &App) -> Vec<(String, String)> {
        app.take_notices()
    }

    #[test]
    fn reads_the_list() {
        let app = app();
        assert_eq!(watched(&app.cfg()), HashSet::from([ALEX]));
        assert_eq!(listed_name(&app.cfg(), ALEX).as_deref(), Some("Alex"));
        assert_eq!(person_id("  123 # x"), Some(123));
        assert_eq!(person_id("# 123"), None);
    }

    #[test]
    fn announces_someone_who_comes_online() {
        let app = app();
        supplemental(&app, &[]);
        on_presence(&app, &presence(ALEX, "online"));
        let n = notices(&app);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].0, "🟢 Alex is online");
        assert_eq!(n[0].1, "On mobile 📱");

        // Idle, then online again: still online, nothing new.
        on_presence(&app, &presence(ALEX, "idle"));
        on_presence(&app, &presence(ALEX, "online"));
        assert!(notices(&app).is_empty());
    }

    #[test]
    fn someone_online_at_start_or_reconnecting_is_not_announced() {
        let app = app();
        supplemental(&app, &[ALEX]);
        on_presence(&app, &presence(ALEX, "dnd"));
        assert!(notices(&app).is_empty(), "already online when Discord loaded");

        on_presence(&app, &presence(ALEX, "offline"));
        on_presence(&app, &presence(ALEX, "online"));
        assert!(notices(&app).is_empty(), "back within five minutes");

        // Offline for a while: announced.
        on_presence(&app, &presence(ALEX, "offline"));
        let long_ago = Instant::now() - Duration::from_secs(600);
        app.session.lock().unwrap().online.offline_since.insert(ALEX, long_ago);
        on_presence(&app, &presence(ALEX, "idle"));
        assert_eq!(notices(&app)[0].0, "🟢 Alex is online (idle)");

        // And not twice in ten minutes.
        on_presence(&app, &presence(ALEX, "offline"));
        app.session.lock().unwrap().online.offline_since.insert(ALEX, long_ago);
        on_presence(&app, &presence(ALEX, "online"));
        assert!(notices(&app).is_empty());
    }

    #[test]
    fn stays_quiet_when_off_unknown_or_in_do_not_disturb() {
        let app = app();
        on_presence(&app, &presence(ALEX, "online"));
        assert!(notices(&app).is_empty(), "before the first presences, an unknown status says nothing");

        let app = app_with_off();
        supplemental(&app, &[]);
        on_presence(&app, &presence(ALEX, "online"));
        assert!(notices(&app).is_empty(), "the mod is off");

        let app = self::app();
        supplemental(&app, &[]);
        on_presence(&app, &presence(7, "online"));
        assert!(notices(&app).is_empty(), "not in the list");
    }

    fn app_with_off() -> std::sync::Arc<App> {
        let app = app();
        crate::settings::update(&app, |c| c.mods.online_alerts = false);
        app
    }

    #[test]
    fn toggles_from_discord() {
        let app = App::for_tests();
        assert!(toggle(&app, 9, "Sam #1\nx"));
        let cfg = app.cfg();
        assert!(cfg.mods.online_alerts);
        assert_eq!(cfg.online_alerts.people, vec!["9  # Sam  1 x".to_string()]);
        assert_eq!(name_of(&app, 9), "Sam  1 x");
        assert!(!toggle(&app, 9, "Sam"));
        assert!(app.cfg().online_alerts.people.is_empty());
    }

    #[test]
    fn names_devices() {
        assert_eq!(devices(&json!({})), "Discord");
        assert_eq!(devices(&json!({ "desktop": "online", "web": "idle" })), "On desktop 💻 and web 🌐");
        assert_eq!(
            devices(&json!({ "desktop": "online", "mobile": "dnd", "web": "idle" })),
            "On desktop 💻, mobile 📱 and web 🌐"
        );
    }
}
