//! Online alerts: a notification when people you chose come online.
//!
//! Discord tells Phoenix about presences: your friends' when Discord has
//! loaded (READY_SUPPLEMENTAL), then each change (PRESENCE_UPDATE); other
//! people's only in servers, through those events or the member lists
//! Phoenix shows (GUILD_MEMBER_LIST_UPDATE, GUILD_MEMBERS_CHUNK). cinder
//! watches the people listed in `[online_alerts] people` and notifies when
//! one goes from offline to online, idle or Do not disturb. Someone back
//! within 90 seconds (a reconnection) is not announced again, and nobody more
//! than once every ten minutes. While you are in Do not disturb, the people
//! who come online are kept and announced together when you leave it.
//!
//! An offline status is only taken as known for friends (Discord always
//! sends theirs) or once seen: for anyone else, cinder first has to see them
//! offline, so that someone online all along is not announced.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tracing::info;

use crate::config::Config;
use crate::plugins::presence::presence_user_id;
use crate::state::App;

/// Back within this long after going offline: a reconnection, not announced.
const RECONNECT: Duration = Duration::from_secs(90);
/// At most one notification per person in this long.
const COOLDOWN: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default)]
pub struct State {
    /// Last status of each watched person.
    status: HashMap<u64, String>,
    offline_since: HashMap<u64, Instant>,
    alerted: HashMap<u64, Instant>,
    /// People who came online while you were in Do not disturb, in order.
    missed: Vec<u64>,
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
    online.missed.clear();
    let presences = &d["merged_presences"];
    let friends = presences["friends"].as_array().into_iter().flatten();
    let members = presences["guilds"].as_array().into_iter().flatten().flat_map(|g| g.as_array().into_iter().flatten());
    for p in friends.chain(members) {
        if let (Some(id), Some(status)) = (presence_user_id(p).filter(|id| watched.contains(id)), p["status"].as_str())
        {
            online.status.insert(id, status.to_string());
        }
    }
    // Friends not in the list are offline; for anyone else, it is not known.
    let friends: Vec<u64> = watched.into_iter().filter(|id| s.received.is_friend(*id)).collect();
    for id in friends {
        s.online.status.entry(id).or_insert_with(|| "offline".into());
    }
}

/// Someone's name for a notification: as you listed them, as Discord sent
/// it, or as cinder knows it.
fn name_for(cfg: &Config, s: &crate::state::Session, id: u64, user: &Value) -> String {
    listed_name(cfg, id)
        .or_else(|| user["global_name"].as_str().or_else(|| user["username"].as_str()).map(str::to_string))
        .or_else(|| {
            let known = s.users_full.get(&id)?;
            known["global_name"].as_str().or_else(|| known["username"].as_str()).map(str::to_string)
        })
        .unwrap_or_else(|| "Someone".into())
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
        let name = name_for(&cfg, &s, id, &d["user"]);
        let o = &mut s.online;
        let now = Instant::now();
        let old = o.status.insert(id, new.to_string());
        if new == "offline" {
            o.offline_since.insert(id, now);
            return;
        }
        // Only from a known offline: someone seen for the first time may
        // have been online all along.
        if old.as_deref() != Some("offline") {
            return;
        }
        let reconnected = o.offline_since.get(&id).is_some_and(|t| now.duration_since(*t) < RECONNECT);
        let recent = o.alerted.get(&id).is_some_and(|t| now.duration_since(*t) < COOLDOWN);
        let skipped = if !cfg.mods.online_alerts {
            Some("the mod is off")
        } else if reconnected {
            Some("back within 90 seconds (a reconnection)")
        } else if recent {
            Some("already announced in the last 10 minutes")
        } else if cfg.online_alerts.quiet_in_dnd && dnd {
            if !o.missed.contains(&id) {
                o.missed.push(id);
            }
            Some("you are in Do not disturb: kept until you leave it")
        } else {
            None
        };
        if let Some(why) = skipped {
            info!("online alert not shown: {why}");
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

/// The presences in a server's member list (GUILD_MEMBER_LIST_UPDATE) or in
/// a chunk of its members (GUILD_MEMBERS_CHUNK): how cinder follows people
/// who are not your friends.
pub fn on_member_presences(app: &App, d: &Value) {
    let watched = watched(&app.cfg());
    if watched.is_empty() {
        return;
    }
    let mut seen = Vec::new();
    for p in d["presences"].as_array().into_iter().flatten() {
        if presence_user_id(p).is_some_and(|id| watched.contains(&id)) {
            seen.push(p.clone());
        }
    }
    for op in d["ops"].as_array().into_iter().flatten() {
        for item in op["items"].as_array().into_iter().flatten().chain(op.get("item")) {
            let member = &item["member"];
            let Some(id) =
                presence_user_id(&member["presence"]).or_else(|| crate::util::snowflake(&member["user"]["id"]))
            else {
                continue;
            };
            if !watched.contains(&id) || !member["presence"].is_object() {
                continue;
            }
            let mut p = member["presence"].clone();
            if let Some(obj) = p.as_object_mut() {
                obj.insert("user".into(), json!({ "id": id.to_string() }));
            }
            seen.push(p);
        }
    }
    for p in seen {
        on_presence(app, &p);
    }
}

/// You left Do not disturb: one notification for the people who came online
/// meanwhile and still are.
pub fn dnd_ended(app: &App) {
    let cfg = app.cfg();
    let names: Vec<String> = {
        let mut s = app.session.lock().unwrap();
        let missed = std::mem::take(&mut s.online.missed);
        let now = Instant::now();
        let still: Vec<u64> =
            missed.into_iter().filter(|id| s.online.status.get(id).is_some_and(|st| st != "offline")).collect();
        for id in &still {
            s.online.alerted.insert(*id, now);
        }
        still.iter().map(|id| name_for(&cfg, &s, *id, &Value::Null)).collect()
    };
    if names.is_empty() || !cfg.mods.online_alerts {
        return;
    }
    let (title, text) = match names.as_slice() {
        [one] => (format!("🟢 {one} came online"), "While you were in Do not disturb".to_string()),
        all => (
            format!("🟢 {} people came online", all.len()),
            format!("While you were in Do not disturb: {}", all.join(", ")),
        ),
    };
    app.notify(&title, &text);
    app.health.acted("online-alerts");
}

/// Is someone's status known to cinder (friends always; anyone else once
/// seen in a server)?
pub fn status_known(app: &App, id: u64) -> bool {
    let s = app.session.lock().unwrap();
    s.received.is_friend(id) || s.presences.contains_key(&id) || s.online.status.contains_key(&id)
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
        // Their status now, so that only a change is announced: offline for
        // a friend cinder has no presence of, unknown for anyone else.
        let mut s = app.session.lock().unwrap();
        let known = s.presences.get(&id).and_then(|p| p["status"].as_str()).map(str::to_string);
        let status = known.or_else(|| s.received.is_friend(id).then(|| "offline".to_string()));
        match status {
            Some(status) => s.online.status.insert(id, status),
            None => s.online.status.remove(&id),
        };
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

    /// Sam is not a friend: Discord sends their status in servers only.
    const SAM: u64 = 7;

    /// Alex is a friend, Sam is not; both are watched.
    fn app() -> std::sync::Arc<App> {
        let app = App::for_tests();
        crate::settings::update(&app, |c| {
            c.mods.online_alerts = true;
            c.online_alerts.people = vec![format!("{ALEX}  # Alex"), format!("{SAM} # Sam"), "not an id".into()];
        });
        let ready = format!(r#"{{"d":{{"relationships":[{{"id":"{ALEX}","type":1}}]}}}}"#);
        crate::plugins::received::on_ready(&app, ready.as_bytes()).unwrap();
        app
    }

    /// A long time ago, for "offline for a while".
    fn long_ago() -> Instant {
        Instant::now() - Duration::from_secs(600)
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
        assert_eq!(watched(&app.cfg()), HashSet::from([ALEX, SAM]));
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
        assert!(notices(&app).is_empty(), "back within 90 seconds");

        // Offline for a while: announced.
        on_presence(&app, &presence(ALEX, "offline"));
        let long_ago = long_ago();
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
        on_presence(&app, &presence(99, "online"));
        assert!(notices(&app).is_empty(), "not in the list");
        on_presence(&app, &presence(SAM, "online"));
        assert!(notices(&app).is_empty(), "not a friend, never seen offline: maybe online all along");
    }

    fn set_status(app: &App, status: &str) {
        let op = format!(r#"{{"op":3,"d":{{"status":"{status}","since":0,"activities":[],"afk":false}}}}"#);
        crate::plugins::status::from_phoenix(app, &op);
    }

    #[test]
    fn do_not_disturb_keeps_alerts_for_later() {
        let app = app();
        supplemental(&app, &[]);
        set_status(&app, "dnd");
        on_presence(&app, &presence(ALEX, "online"));
        assert!(notices(&app).is_empty(), "quiet in Do not disturb");
        set_status(&app, "online");
        let n = notices(&app);
        assert_eq!(n, vec![("🟢 Alex came online".to_string(), "While you were in Do not disturb".to_string())]);
        set_status(&app, "dnd");
        set_status(&app, "online");
        assert!(notices(&app).is_empty(), "told once");

        // Two people, one gone again: only who is still online.
        let app = self::app();
        supplemental(&app, &[]);
        on_member_presences(&app, &json!({ "presences": [presence(SAM, "offline")] }));
        app.session.lock().unwrap().online.offline_since.insert(SAM, long_ago());
        set_status(&app, "dnd");
        on_presence(&app, &presence(ALEX, "online"));
        on_presence(&app, &presence(SAM, "online"));
        on_presence(&app, &presence(ALEX, "offline"));
        set_status(&app, "online");
        assert_eq!(notices(&app)[0].0, "🟢 Sam came online");

        // Asked to tell anyway.
        let app = self::app();
        crate::settings::update(&app, |c| c.online_alerts.quiet_in_dnd = false);
        supplemental(&app, &[]);
        set_status(&app, "dnd");
        on_presence(&app, &presence(ALEX, "online"));
        assert_eq!(notices(&app)[0].0, "🟢 Alex is online");
    }

    #[test]
    fn follows_people_who_are_not_friends_in_member_lists() {
        let app = app();
        supplemental(&app, &[]);
        let list = |status: &str| {
            json!({ "ops": [
                { "op": "SYNC", "items": [{ "group": { "id": "online" } }, { "member": { "user": { "id": SAM.to_string() }, "presence": { "status": status, "client_status": { "desktop": status } } } }] },
                { "op": "UPDATE", "item": { "member": { "user": { "id": "99" }, "presence": { "status": status } } } },
            ]})
        };
        on_member_presences(&app, &list("offline"));
        assert_eq!(app.session.lock().unwrap().online.status.get(&SAM).map(String::as_str), Some("offline"));
        app.session.lock().unwrap().online.offline_since.insert(SAM, long_ago());
        on_member_presences(&app, &list("online"));
        let n = notices(&app);
        assert_eq!(n.len(), 1, "only the watched person");
        assert_eq!(n[0], ("🟢 Sam is online".to_string(), "On desktop 💻".to_string()));
        // Odd shapes are ignored.
        on_member_presences(&app, &json!({ "ops": [{ "items": [1, { "member": 2 }] }, 3], "presences": "x" }));
    }

    #[test]
    fn a_new_watch_knows_offline_only_for_friends() {
        let app = app();
        crate::settings::update(&app, |c| c.online_alerts.people.clear());
        assert!(toggle(&app, ALEX, "Alex"));
        assert!(toggle(&app, SAM, "Sam"));
        let s = app.session.lock().unwrap();
        assert_eq!(
            s.online.status.get(&ALEX).map(String::as_str),
            Some("offline"),
            "a friend without presence is offline"
        );
        assert_eq!(s.online.status.get(&SAM), None, "not known for others");
        drop(s);
        assert!(status_known(&app, ALEX) && !status_known(&app, SAM));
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
