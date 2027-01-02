//! Mods for what you receive.
//!
//! - Messages: people you blocked disappear, "likely spam" is shown, spoilers
//!   are revealed, links to messages get a preview, missing replies and
//!   mentions are loaded.
//! - Profiles: Nitro colors removed, or colors hidden in the bio shown
//!   (FakeProfileThemes), the voice channel the person is in, the names they
//!   used before.
//! - Notifications: a friend removed you, you were removed from a group or a
//!   server, your account logged in somewhere new, one of your keywords.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{debug, info, warn};

use crate::plugins::{guilds, mutual_groups};
use crate::state::App;
use crate::util::{one_line, snowflake};

const FRIEND: u64 = 1;
const BLOCKED: u64 = 2;
/// Discord's "likely spammer" user flag.
const SPAMMER: u64 = 1 << 20;
/// Attachment flag of spoilers.
const ATTACHMENT_SPOILER: u64 = 1 << 3;
/// Something you did yourself (leaving a server…) is not notified for this long.
const OWN_ACTION_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub struct State {
    friends: HashSet<u64>,
    blocked: HashSet<u64>,
    /// user → voice channel.
    voice: HashMap<u64, u64>,
    own_session: Option<String>,
    /// Sessions of your account already seen (None until the first list).
    sessions: Option<HashSet<String>>,
    /// Things you just did: (kind, id) → when.
    own_actions: HashMap<(&'static str, u64), Instant>,
    /// Last names recorded per user, to write the history only on changes.
    last_names: HashMap<u64, String>,
}

#[derive(Deserialize)]
struct Ready {
    d: ReadyData,
}

#[derive(Deserialize)]
struct ReadyData {
    #[serde(default)]
    relationships: Vec<Value>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    guilds: Vec<Value>,
}

pub fn on_ready(app: &App, raw: &[u8]) -> Result<()> {
    let ready: Ready = serde_json::from_slice(raw)?;
    let mut s = app.session.lock().unwrap();
    let r = &mut s.received;
    r.friends.clear();
    r.blocked.clear();
    for rel in &ready.d.relationships {
        let Some(id) = snowflake(&rel["id"]).or_else(|| snowflake(&rel["user_id"])) else { continue };
        match rel["type"].as_u64() {
            Some(FRIEND) => {
                r.friends.insert(id);
            }
            Some(BLOCKED) => {
                r.blocked.insert(id);
            }
            _ => {}
        }
    }
    r.own_session = ready.d.session_id;
    r.sessions = None;
    r.voice.clear();
    for guild in &ready.d.guilds {
        load_voice_states(r, &guild["voice_states"]);
    }
    Ok(())
}

impl State {
    /// The voice channel someone is in, if cinder knows it.
    pub fn voice_channel(&self, user: u64) -> Option<u64> {
        self.voice.get(&user).copied()
    }

    /// Is someone your friend?
    pub fn is_friend(&self, user: u64) -> bool {
        self.friends.contains(&user)
    }

    /// Did you block someone?
    pub fn has_blocked(&self, user: u64) -> bool {
        self.blocked.contains(&user)
    }
}

fn load_voice_states(r: &mut State, list: &Value) {
    for vs in list.as_array().into_iter().flatten() {
        if let (Some(user), Some(channel)) = (snowflake(&vs["user_id"]), snowflake(&vs["channel_id"])) {
            r.voice.insert(user, channel);
        }
    }
}

/// Remembers something you did, so that its event is not notified.
pub fn note_own_action(app: &App, kind: &'static str, id: u64) {
    let mut s = app.session.lock().unwrap();
    let actions = &mut s.received.own_actions;
    actions.retain(|_, at| at.elapsed() < OWN_ACTION_GRACE);
    actions.insert((kind, id), Instant::now());
}

fn did_it_myself(app: &App, kind: &'static str, id: u64) -> bool {
    let s = app.session.lock().unwrap();
    s.received.own_actions.get(&(kind, id)).is_some_and(|at| at.elapsed() < OWN_ACTION_GRACE)
}

fn user_name(app: &App, user: u64, fallback: &Value) -> String {
    let s = app.session.lock().unwrap();
    s.users
        .get(&user)
        .cloned()
        .or_else(|| fallback["global_name"].as_str().or_else(|| fallback["username"].as_str()).map(str::to_string))
        .unwrap_or_else(|| format!("User {user}"))
}

/// Events other than messages: relationships, servers, groups, sessions,
/// voice. Must run before the server tracker (it needs the server's name).
pub fn on_event(app: &App, t: &str, d: &Value) {
    let cfg = app.cfg();
    match t {
        "RELATIONSHIP_ADD" => {
            let Some(id) = snowflake(&d["id"]) else { return };
            let mut s = app.session.lock().unwrap();
            match d["type"].as_u64() {
                Some(FRIEND) => s.received.friends.insert(id),
                Some(BLOCKED) => s.received.blocked.insert(id),
                _ => false,
            };
        }
        "RELATIONSHIP_REMOVE" => {
            let Some(id) = snowflake(&d["id"]) else { return };
            let was_friend = {
                let mut s = app.session.lock().unwrap();
                s.received.blocked.remove(&id);
                s.received.friends.remove(&id)
            };
            if was_friend && cfg.mods.relationship_notifier && !did_it_myself(app, "friend", id) {
                let name = user_name(app, id, &d["user"]);
                app.notify("💔 Friend removed", &format!("{name} is no longer your friend."));
                app.health.acted("removal-alerts");
            }
        }
        "GUILD_DELETE" => {
            let Some(id) = snowflake(&d["id"]) else { return };
            // `unavailable`: a Discord outage, not a removal.
            if d["unavailable"].as_bool() == Some(true)
                || !cfg.mods.relationship_notifier
                || did_it_myself(app, "guild", id)
            {
                return;
            }
            let name = guilds::guild_name(app, id).unwrap_or_else(|| "a server".into());
            app.notify("🚪 Removed from a server", &format!("You are no longer in {name}."));
            app.health.acted("removal-alerts");
        }
        "CHANNEL_RECIPIENT_REMOVE" => {
            let (Some(channel), Some(user)) = (snowflake(&d["channel_id"]), snowflake(&d["user"]["id"])) else {
                return;
            };
            if Some(user) != app.self_id() || !cfg.mods.relationship_notifier || did_it_myself(app, "group", channel) {
                return;
            }
            let name = app
                .session
                .lock()
                .unwrap()
                .group_dms
                .get(&channel)
                .and_then(|g| g.name.clone())
                .unwrap_or_else(|| "a group".into());
            app.notify("🚪 Removed from a group", &format!("You were removed from {name}."));
            app.health.acted("removal-alerts");
        }
        "SESSIONS_REPLACE" => on_sessions(app, d),
        "VOICE_STATE_UPDATE" => {
            let Some(user) = snowflake(&d["user_id"]) else { return };
            let mut s = app.session.lock().unwrap();
            match snowflake(&d["channel_id"]) {
                Some(channel) => s.received.voice.insert(user, channel),
                None => s.received.voice.remove(&user),
            };
        }
        "GUILD_CREATE" => {
            let mut s = app.session.lock().unwrap();
            load_voice_states(&mut s.received, &d["voice_states"]);
        }
        "PRESENCE_UPDATE" if cfg.mods.name_history => observe_names(app, &d["user"]),
        _ => {}
    }
}

/// A new login on your account.
fn on_sessions(app: &App, d: &Value) {
    let ids: HashSet<String> = d
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["session_id"].as_str())
        .filter(|id| *id != "all")
        .map(str::to_string)
        .collect();
    let new: Vec<Value> = {
        let mut s = app.session.lock().unwrap();
        let r = &mut s.received;
        let own = r.own_session.clone();
        let Some(known) = r.sessions.as_mut() else {
            // The first list: what was already there.
            r.sessions = Some(ids);
            return;
        };
        let new: Vec<Value> = d
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| {
                s["session_id"]
                    .as_str()
                    .is_some_and(|id| id != "all" && !known.contains(id) && Some(id) != own.as_deref())
            })
            .cloned()
            .collect();
        known.extend(ids);
        new
    };
    if !app.cfg().mods.new_session_alerts {
        return;
    }
    for session in new {
        let info = &session["client_info"];
        let client = info["client"].as_str().unwrap_or("Discord");
        let os = info["os"].as_str().unwrap_or("an unknown system");
        info!("new session of your account: {client} on {os}");
        app.notify(
            "🔐 New login on your account",
            &format!("{client} on {os}. If it wasn't you, change your password and log out other devices."),
        );
        app.health.acted("login-alerts");
    }
}

/// Remembers the names of a user object, for the name history.
fn observe_names(app: &App, user: &Value) {
    let Some(id) = snowflake(&user["id"]) else { return };
    let Some(username) = user["username"].as_str() else { return };
    let display = user["global_name"].as_str().filter(|n| !n.is_empty());
    let key = format!("{username}\u{1}{}", display.unwrap_or(""));
    {
        let mut s = app.session.lock().unwrap();
        if s.received.last_names.get(&id) == Some(&key) {
            return;
        }
        s.received.last_names.insert(id, key);
    }
    // Device icons and other decorations are not part of the name.
    let display =
        display.map(|d| d.trim_end_matches(|c: char| !c.is_alphanumeric() && !c.is_ascii_punctuation()).trim());
    for name in std::iter::once(username).chain(display) {
        if let Err(e) = app.store.record_name(id, name) {
            debug!("name history: {e}");
        }
    }
    app.health.acted("name-history");
}

fn is_blocked(app: &App, user: u64) -> bool {
    app.session.lock().unwrap().received.blocked.contains(&user)
}

/// A message from someone you blocked, to drop entirely.
pub fn should_drop(app: &App, msg: &Value) -> bool {
    let drop = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]))
        .mods
        .no_blocked_messages
        && snowflake(&msg["author"]["id"]).is_some_and(|u| is_blocked(app, u));
    if drop {
        app.health.acted("no-blocked");
    }
    drop
}

static SPOILER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\|\|(.+?)\|\|").unwrap());

/// Likely-spam flag and spoilers. Returns whether the message changed.
pub fn adjust_message(app: &App, msg: &mut Value) -> bool {
    let cfg = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]));
    let mut changed = false;
    if cfg.mods.show_likely_spam {
        if let Some(flags) = msg["author"]["public_flags"].as_u64().filter(|f| f & SPAMMER != 0) {
            msg["author"]["public_flags"] = json!(flags & !SPAMMER);
            changed = true;
            app.health.acted("likely-spam");
        }
    }
    if cfg.mods.reveal_spoilers {
        let before = changed;
        changed = false;
        if let Some(content) = msg["content"].as_str() {
            if content.contains("||") {
                let revealed = SPOILER.replace_all(content, "$1").into_owned();
                if revealed != content {
                    msg["content"] = json!(revealed);
                    changed = true;
                }
            }
        }
        for a in msg.get_mut("attachments").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(name) = a["filename"].as_str().and_then(|n| n.strip_prefix("SPOILER_")).map(str::to_string) {
                a["filename"] = json!(name);
                changed = true;
            }
            if let Some(flags) = a["flags"].as_u64().filter(|f| f & ATTACHMENT_SPOILER != 0) {
                a["flags"] = json!(flags & !ATTACHMENT_SPOILER);
                changed = true;
            }
        }
        if changed {
            app.health.acted("spoilers");
        }
        changed |= before;
    }
    changed
}

/// A list of messages (history): blocked people, spam and spoilers.
pub fn patch_message_list(app: &App, body: &[u8]) -> Option<Vec<u8>> {
    let cfg = app.cfg();
    if !(cfg.mods.no_blocked_messages
        || cfg.mods.show_likely_spam
        || cfg.mods.reveal_spoilers
        || cfg.mods.message_filters)
    {
        return None;
    }
    let mut list: Vec<Value> = serde_json::from_slice(body).ok()?;
    let before = list.len();
    list.retain(|m| !should_drop(app, m) && !crate::plugins::filters::hides(app, m));
    let mut changed = list.len() != before;
    for m in &mut list {
        changed |= adjust_message(app, m);
        changed |= crate::plugins::filters::apply(app, m, false);
    }
    if changed {
        serde_json::to_vec(&list).ok()
    } else {
        None
    }
}

static WORDS: Mutex<Option<(Vec<String>, Option<Regex>)>> = Mutex::new(None);

/// The keyword found in `text`, if any.
fn keyword_in(words: &[String], text: &str) -> Option<String> {
    let mut cache = WORDS.lock().unwrap();
    if cache.as_ref().is_none_or(|(w, _)| w != words) {
        let alternatives: Vec<String> =
            words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()).map(regex::escape).collect();
        let re = (!alternatives.is_empty())
            .then(|| Regex::new(&format!(r"(?i)\b({})\b", alternatives.join("|"))).ok())
            .flatten();
        *cache = Some((words.to_vec(), re));
    }
    let re = cache.as_ref()?.1.as_ref()?;
    re.find(text).map(|m| m.as_str().to_string())
}

/// A new message, before names are decorated: keywords and name history.
pub fn observe_message(app: &App, msg: &Value) {
    let cfg = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]));
    let author = snowflake(&msg["author"]["id"]);
    let mine = author.is_some() && author == app.self_id();
    if cfg.mods.name_history && !mine {
        observe_names(app, &msg["author"]);
    }
    if cfg.mods.keyword_alerts && !mine {
        if let Some(word) = msg["content"].as_str().and_then(|c| keyword_in(&cfg.keywords.words, c)) {
            let who = msg["author"]["global_name"]
                .as_str()
                .or_else(|| msg["author"]["username"].as_str())
                .unwrap_or("Someone");
            let place = snowflake(&msg["channel_id"])
                .and_then(|c| guilds::describe_channel(app, c))
                .map(|(channel, guild)| format!(" in #{channel} ({guild})"))
                .unwrap_or_default();
            let text = one_line(msg["content"].as_str().unwrap_or_default(), 120);
            app.notify(&format!("🔔 Keyword: {word}"), &format!("{who}{place}: {text}"));
            app.health.acted("keywords");
        }
    }
}

/// A new message, as Phoenix got it: previews and missing parts to load.
pub fn enrich_later(app: &Arc<App>, msg: &Value) {
    let cfg = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]));
    if cfg.mods.message_link_embeds || cfg.mods.fix_missing {
        let app = app.clone();
        let msg = msg.clone();
        tokio::spawn(async move {
            if let Err(e) = enrich(&app, msg).await {
                debug!("message previews: {e:#}");
            }
        });
    }
}

static MESSAGE_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https://(?:ptb\.|canary\.)?discord(?:app)?\.com/channels/(?:\d+|@me)/(\d+)/(\d+)").unwrap()
});
static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<@!?(\d{15,21})>").unwrap());

/// Recently fetched messages and users, so that a link posted twice is not loaded twice.
static FETCHED: LazyLock<Mutex<HashMap<String, Value>>> = LazyLock::new(Default::default);

/// After a crash (safe mode): a lock the crashed code held works again.
pub fn clear_poison() {
    WORDS.clear_poison();
    FETCHED.clear_poison();
}

async fn fetch_cached(app: &App, path: String) -> Option<Value> {
    if let Some(v) = FETCHED.lock().unwrap().get(&path).cloned() {
        return Some(v);
    }
    match crate::discord_api::call(app, http::Method::GET, &path, None).await {
        Ok(v) => {
            let mut cache = FETCHED.lock().unwrap();
            if cache.len() > 500 {
                cache.clear();
            }
            cache.insert(path, v.clone());
            Some(v)
        }
        Err(e) => {
            debug!("loading {path}: {e:#}");
            None
        }
    }
}

async fn fetch_message(app: &App, channel: u64, id: u64) -> Option<Value> {
    let list = fetch_cached(app, format!("/channels/{channel}/messages?around={id}&limit=1")).await?;
    list.as_array()?.iter().find(|m| snowflake(&m["id"]) == Some(id)).cloned()
}

/// A preview of a linked message, as an embed.
fn link_embed(app: &App, linked: &Value, url: &str) -> Value {
    let author = &linked["author"];
    let name = author["global_name"].as_str().or_else(|| author["username"].as_str()).unwrap_or("Unknown");
    let avatar = match (snowflake(&author["id"]), author["avatar"].as_str()) {
        (Some(id), Some(hash)) => Some(format!("https://cdn.discordapp.com/avatars/{id}/{hash}.webp?size=64")),
        _ => None,
    };
    let place = snowflake(&linked["channel_id"])
        .and_then(|c| guilds::describe_channel(app, c))
        .map(|(c, g)| format!("#{c} · {g}"))
        .unwrap_or_else(|| "Linked message".into());
    let text: String = linked["content"].as_str().unwrap_or_default().chars().take(1000).collect();
    let mut embed = json!({
        "type": "rich",
        "url": url,
        "description": if text.is_empty() { "*(no text)*".to_string() } else { text },
        "color": 0x5865f2,
        "author": { "name": name },
        "footer": { "text": place },
        "timestamp": linked["timestamp"],
    });
    if let Some(avatar) = avatar {
        embed["author"]["icon_url"] = json!(avatar);
    }
    let image = linked["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["content_type"].as_str().is_some_and(|t| t.starts_with("image/")))
        .and_then(|a| a["url"].as_str());
    if let Some(image) = image {
        embed["image"] = json!({ "url": image });
    }
    embed
}

/// Loads what a new message needs (linked messages, the replied message,
/// mentioned users) and sends Phoenix the completed message.
async fn enrich(app: &Arc<App>, mut msg: Value) -> Result<()> {
    let cfg = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]));
    let channel = snowflake(&msg["channel_id"]).unwrap_or_default();
    let content = msg["content"].as_str().unwrap_or_default().to_string();
    let mut changed = false;

    if cfg.mods.message_link_embeds {
        for c in MESSAGE_LINK.captures_iter(&content).take(3) {
            let (Ok(link_channel), Ok(link_id)) = (c[1].parse::<u64>(), c[2].parse::<u64>()) else { continue };
            if let Some(linked) = fetch_message(app, link_channel, link_id).await {
                let embed = link_embed(app, &linked, &c[0]);
                if let Some(list) = msg.get_mut("embeds").and_then(Value::as_array_mut) {
                    list.push(embed);
                } else {
                    msg["embeds"] = json!([embed]);
                }
                changed = true;
                app.health.acted("link-previews");
            }
        }
    }
    if cfg.mods.fix_missing {
        // A reply whose original Phoenix did not get.
        let reference = snowflake(&msg["message_reference"]["message_id"]);
        let ref_channel = snowflake(&msg["message_reference"]["channel_id"]).unwrap_or(channel);
        if let (Some(reference), true) = (reference, msg["referenced_message"].is_null() && msg["type"] == 19) {
            if let Some(original) = fetch_message(app, ref_channel, reference).await {
                msg["referenced_message"] = original;
                changed = true;
                app.health.acted("fix-missing");
            }
        }
        // Mentions of users Phoenix does not know.
        let known: HashSet<u64> =
            msg["mentions"].as_array().into_iter().flatten().filter_map(|u| snowflake(&u["id"])).collect();
        let missing: Vec<u64> = MENTION
            .captures_iter(&content)
            .filter_map(|c| c[1].parse::<u64>().ok())
            .filter(|id| !known.contains(id))
            .take(5)
            .collect();
        for id in missing {
            if let Some(user) = fetch_cached(app, format!("/users/{id}")).await.filter(|u| u.is_object()) {
                if let Some(list) = msg.get_mut("mentions").and_then(Value::as_array_mut) {
                    list.push(user);
                } else {
                    msg["mentions"] = json!([user]);
                }
                changed = true;
                app.health.acted("fix-missing");
            }
        }
    }
    if changed {
        app.inject("MESSAGE_UPDATE", msg);
    }
    Ok(())
}

/// The theme colors hidden in a bio by Vencord's FakeProfileThemes
/// (`[#ff0000,#00ff00]` written with invisible characters).
fn hidden_theme(bio: &str) -> Option<[u64; 2]> {
    static THEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[#([0-9a-fA-F]{6}),#([0-9a-fA-F]{6})\]").unwrap());
    let decoded: String = bio
        .chars()
        .filter_map(|c| {
            let code = c as u32;
            (0xE0020..0xE007F).contains(&code).then(|| char::from_u32(code - 0xE0000)).flatten()
        })
        .collect();
    let c = THEME.captures(&decoded)?;
    Some([u64::from_str_radix(&c[1], 16).ok()?, u64::from_str_radix(&c[2], 16).ok()?])
}

/// Does any mod change profiles?
pub fn changes_profiles(app: &App) -> bool {
    let m = &app.cfg().mods;
    m.no_profile_themes || m.fake_profile_themes || m.voice_in_profile || m.name_history
}

/// Someone's profile: colors, voice channel, previous names.
pub fn patch_profile(app: &App, user_id: u64, body: &[u8]) -> Option<Vec<u8>> {
    let cfg = app.cfg();
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let mut changed = false;
    let me = app.self_id() == Some(user_id);

    if cfg.mods.fake_profile_themes && !me {
        let bio = v["user_profile"]["bio"].as_str().or_else(|| v["user"]["bio"].as_str()).unwrap_or_default();
        let has_theme = v["user_profile"]["theme_colors"].as_array().is_some_and(|c| !c.is_empty());
        if let (Some(colors), false, true) = (hidden_theme(bio), has_theme, v["user_profile"].is_object()) {
            v["user_profile"]["theme_colors"] = json!(colors);
            if v["premium_type"].as_u64().unwrap_or(0) == 0 {
                v["premium_type"] = json!(2);
            }
            changed = true;
            app.health.acted("fake-themes");
        }
    }
    if cfg.mods.no_profile_themes && !me {
        let before = changed;
        changed = false;
        for key in ["user_profile", "guild_member_profile"] {
            if let Some(obj) = v.get_mut(key).and_then(Value::as_object_mut) {
                for field in ["theme_colors", "profile_effect", "popout_animation_particle_type", "emoji"] {
                    if obj.get(field).is_some_and(|x| !x.is_null()) {
                        obj.insert(field.into(), Value::Null);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            app.health.acted("no-themes");
        }
        changed |= before;
    }

    let mut lines = Vec::new();
    if cfg.mods.voice_in_profile {
        let channel = app.session.lock().unwrap().received.voice.get(&user_id).copied();
        if let Some(channel) = channel {
            let guild = guilds::describe_channel(app, channel).map(|(_, g)| g).unwrap_or_default();
            lines.push(if guild.is_empty() {
                format!("🔊 In <#{channel}>")
            } else {
                format!("🔊 In <#{channel}> ({guild})")
            });
            app.health.acted("voice-profile");
        }
    }
    if cfg.mods.name_history && !me {
        let current: Vec<&str> =
            [v["user"]["username"].as_str(), v["user"]["global_name"].as_str()].into_iter().flatten().collect();
        match app.store.names(user_id) {
            Ok(names) => {
                let old: Vec<String> = names.into_iter().filter(|n| !current.contains(&n.as_str())).collect();
                if !old.is_empty() {
                    let shown: Vec<String> = old.iter().rev().take(5).cloned().collect();
                    lines.push(format!("📜 Also known as: {}", shown.join(", ")));
                    app.health.acted("name-history");
                }
            }
            Err(e) => warn!("name history: {e}"),
        }
    }
    if !lines.is_empty() {
        let block = format!("-# {}", lines.join("\n-# "));
        changed |= mutual_groups::append_bio(v.get_mut("user_profile"), &block);
    }
    if changed {
        serde_json::to_vec(&v).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(app: &App) {
        let raw = json!({ "op": 0, "t": "READY", "d": {
            "session_id": "mine",
            "relationships": [{ "id": "5", "type": 1 }, { "id": "6", "type": 2 }],
            "guilds": [{ "id": "10", "voice_states": [{ "user_id": "5", "channel_id": "11" }] }]
        }});
        on_ready(app, &serde_json::to_vec(&raw).unwrap()).unwrap();
    }

    #[test]
    fn drops_blocked_people_only_when_asked() {
        let app = App::for_tests();
        ready(&app);
        let msg = json!({ "author": { "id": "6" }, "content": "hi" });
        assert!(!should_drop(&app, &msg));
        app.update_cfg(|c| c.mods.no_blocked_messages = true);
        assert!(should_drop(&app, &msg));
        assert!(!should_drop(&app, &json!({ "author": { "id": "5" } })));
        let list = serde_json::to_vec(&json!([msg, { "author": { "id": "5" }, "content": "yo" }])).unwrap();
        let out: Vec<Value> = serde_json::from_slice(&patch_message_list(&app, &list).unwrap()).unwrap();
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn reveals_spoilers_and_spam() {
        let app = App::for_tests();
        app.update_cfg(|c| {
            c.mods.reveal_spoilers = true;
            c.mods.show_likely_spam = true;
        });
        let mut msg = json!({
            "author": { "id": "2", "public_flags": SPAMMER | 1 },
            "content": "the end: ||he wins|| ok",
            "attachments": [{ "filename": "SPOILER_cat.png", "flags": 8 }]
        });
        assert!(adjust_message(&app, &mut msg));
        assert_eq!(msg["content"], "the end: he wins ok");
        assert_eq!(msg["author"]["public_flags"], 1);
        assert_eq!(msg["attachments"][0]["filename"], "cat.png");
        assert_eq!(msg["attachments"][0]["flags"], 0);
    }

    #[test]
    fn notices_new_sessions_after_the_first_list() {
        let app = App::for_tests();
        ready(&app);
        on_event(
            &app,
            "SESSIONS_REPLACE",
            &json!([{ "session_id": "mine" }, { "session_id": "phone" }, { "session_id": "all" }]),
        );
        assert!(app.take_notices().is_empty());
        on_event(
            &app,
            "SESSIONS_REPLACE",
            &json!([{ "session_id": "mine" }, { "session_id": "phone" }, { "session_id": "new", "client_info": { "client": "web", "os": "linux" } }]),
        );
        let notices = app.take_notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].1.contains("web on linux"));
    }

    #[test]
    fn notifies_removals_but_not_your_own() {
        let app = App::for_tests();
        ready(&app);
        on_event(&app, "RELATIONSHIP_REMOVE", &json!({ "id": "5", "type": 1 }));
        assert_eq!(app.take_notices().len(), 1);
        note_own_action(&app, "guild", 10);
        on_event(&app, "GUILD_DELETE", &json!({ "id": "10" }));
        on_event(&app, "GUILD_DELETE", &json!({ "id": "20", "unavailable": true }));
        assert!(app.take_notices().is_empty());
        on_event(&app, "GUILD_DELETE", &json!({ "id": "30" }));
        assert_eq!(app.take_notices().len(), 1);
    }

    #[test]
    fn finds_keywords_as_words() {
        let words = vec!["cinder".to_string(), "c++".to_string()];
        assert_eq!(keyword_in(&words, "I love Cinder!").as_deref(), Some("Cinder"));
        assert_eq!(keyword_in(&words, "cinders"), None);
        assert_eq!(keyword_in(&[], "cinder"), None);
    }

    #[test]
    fn decodes_hidden_themes() {
        let hidden: String = "[#ff0000,#00ff00]".chars().map(|c| char::from_u32(c as u32 + 0xE0000).unwrap()).collect();
        assert_eq!(hidden_theme(&format!("hello {hidden}")), Some([0xff0000, 0x00ff00]));
        assert_eq!(hidden_theme("hello"), None);
    }

    #[test]
    fn profiles_show_voice_and_old_names() {
        let app = App::for_tests();
        ready(&app);
        app.store.record_name(5, "oldname").unwrap();
        app.store.record_name(5, "bob").unwrap();
        let body =
            serde_json::to_vec(&json!({ "user": { "id": "5", "username": "bob" }, "user_profile": { "bio": "hi" } }))
                .unwrap();
        let out: Value = serde_json::from_slice(&patch_profile(&app, 5, &body).unwrap()).unwrap();
        let bio = out["user_profile"]["bio"].as_str().unwrap();
        assert!(
            bio.contains("🔊 In <#11>") && bio.contains("Also known as: oldname") && !bio.contains("bob,"),
            "{bio}"
        );
    }
}
