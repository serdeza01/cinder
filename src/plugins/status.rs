//! Your status and activities, as others see them.
//!
//! Phoenix tells Discord your status and what you are doing with presence
//! updates (gateway op 3). cinder changes them on the way:
//!
//! - hide games, music or the rest from others;
//! - show an activity of your choice (custom Rich Presence);
//! - do not disturb while you play;
//! - never go idle by yourself;
//! - show what you listen to on Last.fm or ListenBrainz.
//!
//! When a setting changes, cinder sends Discord your presence again (the
//! last one Phoenix sent, changed by the mods).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tracing::{debug, info};

use crate::config::Config;
use crate::state::App;

const PLAYING: u64 = 0;
const STREAMING: u64 = 1;
const LISTENING: u64 = 2;
const WATCHING: u64 = 3;
const CUSTOM_STATUS: u64 = 4;
const COMPETING: u64 = 5;
const MUSIC_POLL: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub struct State {
    /// The last presence Phoenix sent (op 3 data), before the mods.
    base: Option<Value>,
    /// The last status you chose yourself (not set by Discord after inactivity).
    chosen_status: Option<String>,
    /// What you listen to (Last.fm / ListenBrainz): (track, artist).
    track: Option<(String, String)>,
    /// When the custom activity started (ms).
    rpc_since: Option<u64>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

/// Did you choose Do not disturb?
pub fn is_dnd(s: &crate::state::Session) -> bool {
    s.status.chosen_status.as_deref() == Some("dnd")
}

/// Does any mod change your presence?
fn active(cfg: &Config) -> bool {
    let m = &cfg.mods;
    m.hide_activity || m.custom_rpc || m.auto_dnd || m.never_idle || m.music_presence
}

/// A payload Phoenix sends to the gateway: presence updates are changed by
/// the mods (and remembered). Returns the new text, or None to send it as is.
pub fn from_phoenix(app: &App, text: &str) -> Option<String> {
    if !text.contains("\"op\":3") {
        return None;
    }
    let mut v: Value = serde_json::from_str(text).ok()?;
    if v["op"] != 3 || !v["d"].is_object() {
        return None;
    }
    let left_dnd = {
        let mut s = app.session.lock().unwrap();
        let st = &mut s.status;
        let d = &v["d"];
        let was_dnd = st.chosen_status.as_deref() == Some("dnd");
        let auto_idle = d["status"] == "idle" && d["afk"].as_bool() == Some(true);
        if !auto_idle {
            st.chosen_status = d["status"].as_str().map(str::to_string);
        }
        st.base = Some(d.clone());
        was_dnd && st.chosen_status.as_deref() != Some("dnd")
    };
    if left_dnd {
        // Who came online meanwhile.
        crate::plugins::online::dnd_ended(app);
    }
    let cfg = app.cfg();
    if !active(&cfg) {
        return None;
    }
    rewrite(app, &cfg, &mut v["d"]).then(|| v.to_string())
}

/// The presence with the mods applied. Returns whether it changed.
fn rewrite(app: &App, cfg: &Config, d: &mut Value) -> bool {
    let before = d.clone();
    let (chosen, track, rpc_since) = {
        let s = app.session.lock().unwrap();
        (s.status.chosen_status.clone(), s.status.track.clone(), s.status.rpc_since)
    };
    let mut activities: Vec<Value> = d["activities"].as_array().cloned().unwrap_or_default();
    let playing = activities.iter().any(|a| a["type"] == PLAYING);

    if cfg.mods.never_idle && d["status"] == "idle" && d["afk"].as_bool() == Some(true) {
        d["status"] = json!(chosen.unwrap_or_else(|| "online".into()));
        d["afk"] = json!(false);
        d["since"] = json!(0);
        app.health.acted("never-idle");
    }
    if cfg.mods.auto_dnd && playing && d["status"] == "online" {
        let status = match cfg.dnd.status.as_str() {
            s @ ("idle" | "invisible") => s,
            _ => "dnd",
        };
        d["status"] = json!(status);
        app.health.acted("auto-dnd");
    }
    if cfg.mods.hide_activity {
        let a = &cfg.activity;
        let count = activities.len();
        activities.retain(|act| match act["type"].as_u64().unwrap_or(PLAYING) {
            CUSTOM_STATUS => true,
            PLAYING | COMPETING => !a.hide_games,
            LISTENING => !a.hide_music,
            STREAMING | WATCHING => !a.hide_other,
            _ => true,
        });
        if activities.len() != count {
            app.health.acted("hide-activity");
        }
    }
    if cfg.mods.custom_rpc && !cfg.rpc.name.trim().is_empty() {
        let kind = match cfg.rpc.kind.as_str() {
            "listening" => LISTENING,
            "watching" => WATCHING,
            "competing" => COMPETING,
            _ => PLAYING,
        };
        let mut act = json!({ "type": kind, "name": cfg.rpc.name.trim(), "flags": 0 });
        if !cfg.rpc.details.trim().is_empty() {
            act["details"] = json!(cfg.rpc.details.trim());
        }
        if !cfg.rpc.state.trim().is_empty() {
            act["state"] = json!(cfg.rpc.state.trim());
        }
        if cfg.rpc.show_elapsed {
            act["timestamps"] = json!({ "start": rpc_since.unwrap_or_else(now_ms) });
        }
        activities.retain(|a| a["name"] != act["name"]);
        insert_after_custom_status(&mut activities, act);
        app.health.acted("custom-activity");
    }
    if cfg.mods.music_presence {
        if let Some((title, artist)) = track {
            let service = if cfg.music.service == "lastfm" { "Last.fm" } else { "ListenBrainz" };
            let act = json!({ "type": LISTENING, "name": service, "details": title, "state": format!("by {artist}"), "flags": 0 });
            activities.retain(|a| a["name"] != service);
            insert_after_custom_status(&mut activities, act);
            app.health.acted("music");
        }
    }
    d["activities"] = Value::Array(activities);
    *d != before
}

fn insert_after_custom_status(list: &mut Vec<Value>, act: Value) {
    let at = list.iter().position(|a| a["type"] != CUSTOM_STATUS).unwrap_or(list.len());
    list.insert(at, act);
}

/// Sends Discord your presence again with the mods applied (after a change
/// of settings, or of the music you listen to).
pub fn resend(app: &App) {
    let cfg = app.cfg();
    let base = {
        let mut s = app.session.lock().unwrap();
        if cfg.mods.custom_rpc && s.status.rpc_since.is_none() {
            s.status.rpc_since = Some(now_ms());
        }
        if !cfg.mods.custom_rpc {
            s.status.rpc_since = None;
        }
        s.status.base.clone()
    };
    let Some(mut d) = base else { return };
    rewrite(app, &cfg, &mut d);
    if let Some(tx) = app.upstream.lock().unwrap().as_ref() {
        let _ = tx.send(json!({ "op": 3, "d": d }));
        debug!("presence sent again");
    }
}

/// Did a setting the presence depends on change?
pub fn settings_changed(old: &Config, new: &Config) -> bool {
    let (a, b) = (&old.mods, &new.mods);
    (a.hide_activity, a.custom_rpc, a.auto_dnd, a.never_idle, a.music_presence)
        != (b.hide_activity, b.custom_rpc, b.auto_dnd, b.never_idle, b.music_presence)
        || serde_json::to_value(&old.activity).ok() != serde_json::to_value(&new.activity).ok()
        || serde_json::to_value(&old.rpc).ok() != serde_json::to_value(&new.rpc).ok()
        || old.dnd.status != new.dnd.status
}

/// What you listen to now, from Last.fm or ListenBrainz.
async fn now_playing(cfg: &Config) -> anyhow::Result<Option<(String, String)>> {
    let user = cfg.music.username.trim();
    if user.is_empty() {
        return Ok(None);
    }
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("cinder/", env!("CARGO_PKG_VERSION")))
        .build()?;
    if cfg.music.service == "lastfm" {
        let key = cfg.music.lastfm_api_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let url = format!(
            "https://ws.audioscrobbler.com/2.0/?method=user.getrecenttracks&limit=1&format=json&user={}&api_key={}",
            crate::util::url_encode(user),
            crate::util::url_encode(key)
        );
        let v: Value = serde_json::from_slice(&client.get(url).send().await?.bytes().await?)?;
        let track = &v["recenttracks"]["track"][0];
        if track["@attr"]["nowplaying"] != "true" {
            return Ok(None);
        }
        return Ok(Some((
            track["name"].as_str().unwrap_or_default().to_string(),
            track["artist"]["#text"].as_str().unwrap_or_default().to_string(),
        )));
    }
    let url = format!("https://api.listenbrainz.org/1/user/{}/playing-now", crate::util::url_encode(user));
    let v: Value = serde_json::from_slice(&client.get(url).send().await?.bytes().await?)?;
    let meta = &v["payload"]["listens"][0]["track_metadata"];
    Ok(meta["track_name"]
        .as_str()
        .map(|t| (t.to_string(), meta["artist_name"].as_str().unwrap_or_default().to_string())))
}

/// Follows the music you listen to while the mod is on.
pub async fn run(app: Arc<App>) {
    loop {
        tokio::time::sleep(MUSIC_POLL).await;
        let cfg = app.cfg();
        if !cfg.mods.music_presence {
            continue;
        }
        let track = match now_playing(&cfg).await {
            Ok(t) => t,
            Err(e) => {
                debug!("music presence: {e:#}");
                continue;
            }
        };
        let changed = {
            let mut s = app.session.lock().unwrap();
            let changed = s.status.track != track;
            s.status.track = track.clone();
            changed
        };
        if changed {
            if let Some((title, _)) = &track {
                info!("music presence: now {}", crate::util::one_line(title, 40));
            }
            resend(&app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op3(app: &App, d: Value) -> Value {
        let text = json!({ "op": 3, "d": d }).to_string();
        match from_phoenix(app, &text) {
            Some(out) => serde_json::from_str::<Value>(&out).unwrap()["d"].clone(),
            None => serde_json::from_str::<Value>(&text).unwrap()["d"].clone(),
        }
    }

    fn game() -> Value {
        json!({ "type": 0, "name": "Some Game" })
    }

    #[test]
    fn leaves_presence_alone_when_off() {
        let app = App::for_tests();
        assert!(from_phoenix(&app, r#"{"op":1,"d":5}"#).is_none());
        assert!(from_phoenix(
            &app,
            &json!({ "op": 3, "d": { "status": "online", "activities": [game()] } }).to_string()
        )
        .is_none());
    }

    #[test]
    fn hides_games_and_plays_dnd() {
        let app = App::for_tests();
        app.update_cfg(|c| {
            c.mods.hide_activity = true;
            c.mods.auto_dnd = true;
        });
        let d = op3(
            &app,
            json!({ "status": "online", "since": 0, "afk": false,
            "activities": [{ "type": 4, "name": "Custom Status", "state": "hi" }, game(), { "type": 2, "name": "Spotify" }] }),
        );
        assert_eq!(d["status"], "dnd");
        let names: Vec<&str> =
            d["activities"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Custom Status", "Spotify"]);
    }

    #[test]
    fn never_idle_keeps_the_chosen_status() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.never_idle = true);
        op3(&app, json!({ "status": "dnd", "since": 0, "afk": false, "activities": [] }));
        let d = op3(&app, json!({ "status": "idle", "since": 1000, "afk": true, "activities": [] }));
        assert_eq!(d["status"], "dnd");
        assert_eq!(d["afk"], false);
        // Chosen by hand: kept.
        let d = op3(&app, json!({ "status": "idle", "since": 0, "afk": false, "activities": [] }));
        assert_eq!(d["status"], "idle");
    }

    #[test]
    fn adds_a_custom_activity() {
        let app = App::for_tests();
        app.update_cfg(|c| {
            c.mods.custom_rpc = true;
            c.rpc.name = "Building cinder".into();
            c.rpc.details = "in Rust".into();
            c.rpc.kind = "competing".into();
        });
        let d = op3(
            &app,
            json!({ "status": "online", "since": 0, "afk": false, "activities": [{ "type": 4, "name": "Custom Status" }] }),
        );
        assert_eq!(d["activities"][1]["name"], "Building cinder");
        assert_eq!(d["activities"][1]["type"], COMPETING);
        assert_eq!(d["activities"][1]["details"], "in Rust");
        assert!(d["activities"][1]["timestamps"]["start"].as_u64().is_some());
    }
}
