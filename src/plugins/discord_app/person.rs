//! The panel of a person: right-click someone → Apps → cinder → About them.
//!
//! One page with what cinder knows about them (status and devices, what they
//! are doing, their voice channel, friend or blocked, account age, when they
//! joined the server, group DMs in common, previous names, ReviewDB reviews)
//! and what you can do: your own nickname for them, online alerts, a ReviewDB
//! review, their permissions in the server.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tracing::info;

use super::{button, modal_value, row, Reply, View, PRIMARY, SECONDARY, SUCCESS};
use crate::plugins::{actions, external, mutual_groups, online, presence, rich_ui};
use crate::settings;
use crate::state::App;
use crate::util::{one_line, snowflake};

/// Someone whose panel was opened, as the right-click described them, for
/// the buttons of the panel.
#[derive(Clone, Default)]
struct Person {
    user: Value,
    /// Their member in the server the panel was opened in (nickname, roles,
    /// join date), or null.
    member: Value,
    /// ReviewDB: how many reviews, and a few of them (fetched once).
    reviews: Option<(u64, Vec<String>)>,
}

/// The people whose panel was opened, kept in memory (at most [`KEPT`]).
static PEOPLE: LazyLock<Mutex<HashMap<u64, Person>>> = LazyLock::new(Default::default);
const KEPT: usize = 100;

fn remember(id: u64, person: Person) {
    let mut people = PEOPLE.lock().unwrap();
    if people.len() >= KEPT && !people.contains_key(&id) {
        if let Some(old) = people.keys().next().copied() {
            people.remove(&old);
        }
    }
    people.insert(id, person);
}

/// Someone opened before, or what the session knows about them (after a
/// restart of cinder).
fn recall(app: &App, id: u64) -> Person {
    if let Some(person) = PEOPLE.lock().unwrap().get(&id) {
        return person.clone();
    }
    let user = app.session.lock().unwrap().users_full.get(&id).cloned();
    Person { user: user.unwrap_or_else(|| json!({ "id": id.to_string() })), ..Default::default() }
}

/// Text from Discord, shown as is (no accidental bold, spoilers or code).
fn plain(text: &str, width: usize) -> String {
    one_line(text, width)
        .replace('\\', "\\\\")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('~', "\\~")
        .replace('|', "\\|")
        .replace('`', "'")
}

fn display_name(user: &Value) -> String {
    user["global_name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .or_else(|| user["username"].as_str())
        .unwrap_or("them")
        .to_string()
}

/// Their status, devices and activities.
fn status_lines(p: &Value) -> Vec<String> {
    let status = match p["status"].as_str().unwrap_or("offline") {
        "online" => "🟢 Online",
        "idle" => "🌙 Idle",
        "dnd" => "⛔ Do not disturb",
        _ => "⚫ Offline",
    };
    let devices = presence::platform_icons(&p["client_status"]);
    let mut lines = vec![if devices.is_empty() { status.to_string() } else { format!("{status} · {devices}") }];
    for a in p["activities"].as_array().into_iter().flatten().take(3) {
        let name = plain(a["name"].as_str().unwrap_or_default(), 60);
        let line = match a["type"].as_u64() {
            Some(4) => a["state"].as_str().filter(|s| !s.trim().is_empty()).map(|s| format!("💬 “{}”", plain(s, 80))),
            Some(2) if a["name"] == "Spotify" => {
                let track = plain(a["details"].as_str().unwrap_or("a song"), 60);
                let artist = plain(a["state"].as_str().unwrap_or("someone"), 40);
                Some(format!("🎵 Listening to **{track}** by {artist}"))
            }
            Some(0) => Some(format!("🎮 Playing **{name}**")),
            Some(1) => Some(format!("📺 Streaming **{name}**")),
            Some(2) => Some(format!("🎵 Listening to **{name}**")),
            Some(3) => Some(format!("📺 Watching **{name}**")),
            Some(5) => Some(format!("🏆 Competing in **{name}**")),
            _ => None,
        };
        lines.extend(line);
    }
    lines
}

/// A date from Discord (`2021-05-01T12:34:56.789+00:00`) as a unix time.
fn unix_of(date: &str) -> Option<i64> {
    time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc3339).ok().map(|t| t.unix_timestamp())
}

/// The panel. `guild`: the server it is opened in, if any.
fn view(app: &App, id: u64, person: &Person, guild: Option<u64>, note: Option<&str>) -> View {
    let cfg = app.cfg();
    let user = &person.user;
    let member = &person.member;
    let me = app.self_id() == Some(id);
    let username = user["username"].as_str().unwrap_or_default();

    let mut head = format!("### {}", plain(&display_name(user), 80));
    let mut about = Vec::new();
    if !username.is_empty() {
        about.push(format!("@{}", plain(username, 40)));
    }
    if user["bot"].as_bool() == Some(true) {
        about.push("🤖 bot".into());
    }
    if let Some(nick) = member["nick"].as_str().filter(|n| !n.is_empty()) {
        about.push(format!("“{}” in this server", plain(nick, 40)));
    }
    if !about.is_empty() {
        head.push_str(&format!("\n-# {}", about.join(" · ")));
    }
    if let Some(local) = presence::local_nickname(&cfg, id) {
        head.push_str(&format!("\n-# You call them **{}** (only you see it)", plain(&local, 40)));
    }

    // What cinder knows.
    let mut facts = Vec::new();
    let (presence, voice, friend, blocked, dnd) = {
        let s = app.session.lock().unwrap();
        (
            s.presences.get(&id).cloned(),
            s.received.voice_channel(id),
            s.received.is_friend(id),
            s.received.has_blocked(id),
            crate::plugins::status::is_dnd(&s),
        )
    };
    if let Some(p) = presence {
        facts.extend(status_lines(&p));
    }
    if let Some(channel) = voice {
        facts.push(format!("🔊 In <#{channel}>"));
    }
    if friend {
        facts.push("🤝 Your friend".into());
    }
    if blocked {
        facts.push("🚫 You blocked them".into());
    }
    let created = actions::created_at(id);
    facts.push(format!("📅 On Discord since <t:{created}:D> (<t:{created}:R>)"));
    if let Some(joined) = member["joined_at"].as_str().and_then(unix_of) {
        facts.push(format!("📥 In this server since <t:{joined}:D>"));
    }
    let groups = mutual_groups::groups_with(app, id);
    if !groups.is_empty() {
        let shown: Vec<String> = groups.iter().take(5).map(|(g, _)| format!("<#{g}>")).collect();
        let more = if groups.len() > 5 { format!(" and {} more", groups.len() - 5) } else { String::new() };
        facts.push(format!("👥 Groups in common: {}{more}", shown.join(", ")));
    }
    let current = [user["username"].as_str(), user["global_name"].as_str()];
    let old: Vec<String> =
        app.store.names(id).unwrap_or_default().into_iter().filter(|n| !current.contains(&Some(n.as_str()))).collect();
    if !old.is_empty() {
        let shown: Vec<String> =
            old.iter().rev().take(5).map(|n| format!("`{}`", one_line(n, 32).replace('`', "'"))).collect();
        facts.push(format!("📜 Also known as {}", shown.join(", ")));
    }
    let watching = online::watched(&cfg).contains(&id);
    if watching {
        let mut line = "🔔 cinder tells you when they come online".to_string();
        if !online::status_known(app, id) {
            line.push_str(
                "\n-# ⚠️ Discord sends no status for them yet: it always does for your friends, for others only in \
                 a server where Phoenix shows the members.",
            );
        }
        if dnd && cfg.online_alerts.quiet_in_dnd {
            line.push_str("\n-# You are in Do not disturb: cinder tells you who came online when you leave it.");
        }
        facts.push(line);
    }
    let reviews = person.reviews.as_ref().map(|(count, quotes)| match count {
        0 => "⭐ No ReviewDB review yet.".to_string(),
        n => format!("⭐ **ReviewDB** · {n} review{}\n{}", if *n == 1 { "" } else { "s" }, quotes.join("\n")),
    });

    // What you can do.
    let mut actions = vec![button(SECONDARY, "My nickname for them", "✏️", &format!("cinder:p-nick:{id}"))];
    if !me {
        actions.push(if watching {
            button(SUCCESS, "Online alerts: on", "🔔", &format!("cinder:p-online:{id}"))
        } else {
            button(SECONDARY, "Online alerts", "🔔", &format!("cinder:p-online:{id}"))
        });
        actions.push(button(SECONDARY, "Write a review", "⭐", &format!("cinder:p-review:{id}")));
    }
    if guild.is_some() {
        actions.push(button(SECONDARY, "Permissions here", "🛡️", &format!("cinder:p-perms:{id}")));
    }

    let mut parts = vec![rich_ui::section(head.clone(), rich_ui::avatar(id, user))];
    if let Some(note) = note {
        parts.push(rich_ui::text(note));
    }
    parts.push(rich_ui::separator(false));
    parts.push(rich_ui::text(facts.join("\n")));
    if let Some(reviews) = &reviews {
        parts.push(rich_ui::separator(false));
        parts.push(rich_ui::text(reviews.clone()));
    }
    parts.push(rich_ui::separator(false));
    parts.push(row(actions.clone()));

    let mut content = head;
    for block in note.map(str::to_string).into_iter().chain([facts.join("\n")]).chain(reviews) {
        content.push_str(&format!("\n\n{block}"));
    }
    View {
        content: content.chars().take(1900).collect(),
        components: vec![row(actions)],
        embeds: Vec::new(),
        rich: vec![rich_ui::container(parts)],
    }
}

/// Right-click someone → About them: their ReviewDB reviews (when that mod
/// is on), then their panel.
pub(super) async fn open(app: &Arc<App>, id: u64, user: &Value, member: &Value, guild: Option<u64>) -> View {
    let user = if user.is_object() { user.clone() } else { recall(app, id).user };
    let mut person = Person { user, member: member.clone(), reviews: None };
    if app.cfg().mods.review_db {
        person.reviews = tokio::time::timeout(Duration::from_secs(3), external::reviews(id)).await.ok().flatten();
        if person.reviews.is_some() {
            app.health.acted("reviewdb");
        }
    }
    remember(id, person.clone());
    view(app, id, &person, guild, None)
}

/// Is this a button of a person's panel?
pub(super) fn is_button(custom_id: &str) -> bool {
    custom_id.starts_with("cinder:p-") || custom_id.starts_with("cinder:person:")
}

/// A button of a person's panel was clicked.
pub(super) async fn button_clicked(app: &Arc<App>, payload: &Value) -> Reply {
    let custom_id = payload["data"]["custom_id"].as_str().unwrap_or_default();
    let (action, id) = custom_id.strip_prefix("cinder:").and_then(|r| r.split_once(':')).unwrap_or_default();
    let Ok(id) = id.parse::<u64>() else { return Reply::Update(View::text("cinder no longer knows this person.")) };
    let guild = snowflake(&payload["guild_id"]);
    let person = recall(app, id);
    let name = display_name(&person.user);
    match action {
        "p-online" => {
            let watching = online::toggle(app, id, &name);
            info!("online alerts {} for someone (person panel)", if watching { "on" } else { "off" });
            let online_now = app
                .session
                .lock()
                .unwrap()
                .presences
                .get(&id)
                .and_then(|p| p["status"].as_str())
                .is_some_and(|st| st != "offline");
            let note = if watching && online_now {
                format!(
                    "🔔 **{}** is online right now: cinder tells you the next time they come online (after more than \
                     90 seconds offline).",
                    plain(&name, 40)
                )
            } else if watching {
                format!(
                    "🔔 cinder will tell you when **{}** comes online (a notification on your computer).",
                    plain(&name, 40)
                )
            } else {
                format!("🔕 No more alerts when **{}** comes online.", plain(&name, 40))
            };
            Reply::Update(view(app, id, &person, guild, Some(&note)))
        }
        "p-nick" => nickname_window(app, id, &name),
        "p-review" => review_start(app, id, &name),
        "p-perms" => {
            let roles: Vec<u64> = match person.member["roles"].as_array() {
                Some(list) => list.iter().filter_map(snowflake).collect(),
                None if app.self_id() == Some(id) => guild.map(|g| actions::my_roles(app, g)).unwrap_or_default(),
                None => Vec::new(),
            };
            let text = actions::permissions(app, guild, id, &roles).await;
            let back = row(vec![button(SECONDARY, "Back", "◀️", &format!("cinder:person:{id}"))]);
            Reply::Update(View { content: text, components: vec![back], ..Default::default() })
        }
        _ => Reply::Update(view(app, id, &person, guild, None)),
    }
}

/// The window to set your own nickname for someone.
pub(super) fn nickname_window(app: &App, id: u64, name: &str) -> Reply {
    let current = presence::local_nickname(&app.cfg(), id).unwrap_or_default();
    Reply::Modal {
        custom_id: format!("cinder:nick:{id}"),
        title: one_line(&format!("My nickname for {name}"), 40),
        components: vec![row(vec![json!({
            "type": 4,
            "custom_id": "nickname",
            "label": "Nickname (empty to remove it)",
            "style": 1,
            "min_length": 0,
            "max_length": 32,
            "required": false,
            "value": current,
            "placeholder": "Only you will see it",
        })])],
    }
}

/// Writing a ReviewDB review: connect first, then the window.
pub(super) fn review_start(app: &App, id: u64, name: &str) -> Reply {
    if external::reviewdb_token(app).is_none() {
        return Reply::Update(View {
            content: "⭐ To write reviews, cinder connects to ReviewDB with your Discord account, like Vencord does: \
                      Discord lets ReviewDB's app know who you are (nothing else), and ReviewDB gives cinder a key, \
                      kept on this computer."
                .into(),
            components: vec![row(vec![
                button(PRIMARY, "Connect ReviewDB", "⭐", "cinder:reviewdb-connect"),
                button(SECONDARY, "Back", "◀️", &format!("cinder:person:{id}")),
            ])],
            ..Default::default()
        });
    }
    Reply::Modal {
        custom_id: format!("cinder:review:{id}"),
        title: one_line(&format!("Review of {name}"), 40),
        components: vec![row(vec![json!({
            "type": 4,
            "custom_id": "comment",
            "label": "Your review (public on ReviewDB)",
            "style": 2,
            "min_length": 1,
            "max_length": 1000,
            "required": true,
            "placeholder": "Everyone using ReviewDB will see it",
        })])],
    }
}

/// Is this the window of a person's nickname or review?
pub(super) fn is_window(custom_id: &str) -> bool {
    custom_id.starts_with("cinder:nick:") || custom_id.starts_with("cinder:review:")
}

/// The nickname or review window was sent: saved or posted, then the panel
/// again with what happened (in place when it came from the panel).
pub(super) async fn window_sent(app: &Arc<App>, payload: &Value) -> Reply {
    let data = &payload["data"];
    let custom_id = data["custom_id"].as_str().unwrap_or_default();
    let (kind, id) = custom_id.strip_prefix("cinder:").and_then(|r| r.split_once(':')).unwrap_or_default();
    let id: u64 = id.parse().unwrap_or_default();
    let note = match kind {
        "nick" => save_nickname(app, id, &modal_value(data, "nickname")),
        _ => match external::add_review(app, id, &modal_value(data, "comment")).await {
            Ok(answer) => format!("⭐ {answer}"),
            Err(e) => format!("⚠️ Could not post the review: {e:#}"),
        },
    };
    let mut person = recall(app, id);
    if kind == "review" && app.cfg().mods.review_db {
        // With the new review.
        person.reviews = tokio::time::timeout(Duration::from_secs(3), external::reviews(id)).await.ok().flatten();
        remember(id, person.clone());
    }
    let view = view(app, id, &person, snowflake(&payload["guild_id"]), Some(&note));
    if snowflake(&payload["message_id"]).is_some() {
        Reply::Update(view)
    } else {
        Reply::Message(view)
    }
}

/// Your own nickname for someone (only you see it).
fn save_nickname(app: &App, user: u64, nickname: &str) -> String {
    let nickname = nickname.replace(':', " ").trim().to_string();
    settings::update(app, |c| {
        c.local_names
            .names
            .retain(|line| line.split_once(':').and_then(|(id, _)| id.trim().parse::<u64>().ok()) != Some(user));
        if !nickname.is_empty() {
            c.local_names.names.push(format!("{user}: {nickname}"));
            c.mods.local_nicknames = true;
        }
    });
    if nickname.is_empty() {
        "✅ Your nickname for them is removed.".to_string()
    } else {
        format!("✅ You now see them as **{}**. Only you see it.", plain(&nickname, 32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    /// What the answer shows, as JSON (the rich panel, or the classic view
    /// in a box).
    fn rich(reply: Reply) -> String {
        match reply {
            Reply::Update(v) | Reply::Message(v) if v.rich.is_empty() => {
                serde_json::to_string(&rich_ui::simple(&v.content, &v.components)).unwrap()
            }
            Reply::Update(v) | Reply::Message(v) => v.rich[0].to_string(),
            Reply::Modal { custom_id, .. } => format!("window {custom_id}"),
        }
    }

    #[test]
    fn the_panel_fits_discord_limits_with_everything_known() {
        let app = App::for_tests();
        let id = 42u64 << 22;
        crate::plugins::received::on_ready(
            &app,
            format!(r#"{{"d":{{"relationships":[{{"id":"{id}","type":1}}]}}}}"#).as_bytes(),
        )
        .unwrap();
        app.session.lock().unwrap().presences.insert(
            id,
            json!({ "status": "online", "client_status": { "desktop": "online", "mobile": "idle" }, "activities": [
                { "type": 4, "state": "**brb** ".repeat(30) },
                { "type": 2, "name": "Spotify", "details": "Song ".repeat(30), "state": "Band" },
                { "type": 0, "name": "Minecraft" },
            ]}),
        );
        for n in 0..10 {
            app.store.record_name(id, &format!("old_name_{n}")).unwrap();
        }
        let user = json!({ "id": id.to_string(), "username": "ann", "global_name": "Ann *the* best", "avatar": "abc" });
        let member = json!({ "nick": "Annie", "roles": ["1"], "joined_at": "2021-05-01T12:34:56.789000+00:00" });
        let mut person = Person { user: user.clone(), member, reviews: None };
        person.reviews = Some((12, vec![format!("> “{}” · bob", "nice ".repeat(18)); 3]));
        let panel = view(&app, id, &person, Some(5), Some("note"));
        assert!(
            rich_ui::fits(&panel.rich),
            "{} components, {} characters",
            rich_ui::count(&panel.rich),
            rich_ui::text_len(&panel.rich)
        );
        assert!(panel.content.chars().count() <= 2000);
        let text = panel.rich[0].to_string();
        for part in [
            "🤝 Your friend",
            "💻📱",
            "Minecraft",
            "In this server since <t:1619872496:D>",
            "`old_name_9`",
            "Ann \\\\*the\\\\* best",
            "Permissions here",
            "12 reviews",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        // Someone cinder knows nothing about, in a DM.
        let empty = view(&app, 7, &Person::default(), None, None);
        assert!(rich_ui::fits(&empty.rich));
        assert!(!empty.rich[0].to_string().contains("Permissions here"));
    }

    #[test]
    fn buttons_and_windows_of_the_panel() {
        let app = App::for_tests();
        let rt = rt();
        let user = json!({ "id": "42", "username": "ann" });
        rt.block_on(open(&app, 42, &user, &Value::Null, Some(5)));
        let click = |id: &str| {
            let payload = json!({ "type": 3, "guild_id": "5", "message_id": "9", "data": { "custom_id": id } });
            rich(rt.block_on(button_clicked(&app, &payload)))
        };
        assert!(click("cinder:p-online:42").contains("will tell you when **ann**"));
        assert!(online::watched(&app.cfg()).contains(&42));
        assert!(click("cinder:p-online:42").contains("No more alerts"));
        assert_eq!(click("cinder:p-nick:42"), "window cinder:nick:42");
        assert!(click("cinder:p-review:42").contains("Connect ReviewDB"), "connect first");
        assert!(click("cinder:p-perms:42").contains("cinder:person:42"), "back to the panel");
        assert!(click("cinder:person:42").contains("My nickname for them"));
        // The nickname window was sent from the panel: saved, panel in place.
        let sent = json!({ "type": 5, "message_id": "9", "data": { "custom_id": "cinder:nick:42",
            "components": [{ "type": 1, "components": [{ "type": 4, "custom_id": "nickname", "value": "Mom" }] }] } });
        let reply = rt.block_on(window_sent(&app, &sent));
        assert!(matches!(reply, Reply::Update(_)));
        assert!(rich(reply).contains("You call them **Mom**"));
        assert_eq!(presence::local_nickname(&app.cfg(), 42).as_deref(), Some("Mom"));
    }
}
