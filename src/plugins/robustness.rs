//! Robustness tests: Discord events and API answers shaped like the ones
//! Phoenix gets, then the same with fields missing or of another type (what a
//! change on Discord's side could look like), go through every mod at once.
//! No mod may crash, and what goes to Phoenix must stay valid JSON.
//!
//! The samples are written by hand from the shapes cinder works with: they
//! hold no real data.

use std::sync::Arc;

use bytes::Bytes;
use http::{header, HeaderMap};
use serde_json::{json, Value};

use crate::plugins::{discord_app, message_logger, mutual_groups, on_gateway_payload, outgoing, received};
use crate::settings::{self, Mod};
use crate::state::App;

const ME: &str = "1180000000000000001";
const FRIEND: &str = "1180000000000000002";
const OTHER: &str = "1180000000000000003";
const GUILD: &str = "1190000000000000001";
const PARTIAL_GUILD: &str = "1190000000000000002";
const NEW_GUILD: &str = "1190000000000000003";
const ROLE: &str = "1190000000000000011";
const TEXT: &str = "1200000000000000001";
const HIDDEN: &str = "1200000000000000002";
const VOICE: &str = "1200000000000000003";
const THREAD: &str = "1200000000000000004";
const DM: &str = "1200000000000000010";
const GROUP: &str = "1200000000000000011";
const NEW_GROUP: &str = "1200000000000000012";
const MSG0: &str = "1300000000000000000";
const MSG1: &str = "1300000000000000001";
const MSG2: &str = "1300000000000000002";
const MSG3: &str = "1300000000000000003";
const ATTACHMENT: &str = "1300000000000000100";
const EMOJI: &str = "1300000000000000200";
const STICKER: &str = "1300000000000000300";

/// Values a field could suddenly have.
fn odd_values() -> Vec<Value> {
    vec![
        Value::Null,
        json!(""),
        json!("not a number"),
        json!(0),
        json!(-1),
        json!(18446744073709551615u64),
        json!(true),
        json!([]),
        json!({}),
    ]
}

/// Every change of one field: removed, or given an odd value, down to
/// `depth` levels under `pointer` (the first item of arrays only).
fn variants_under(root: &Value, pointer: &str, depth: usize, out: &mut Vec<(String, Value)>) {
    let Some(node) = root.pointer(pointer) else { return };
    let children: Vec<String> = match node {
        Value::Object(map) => map.keys().map(|k| k.replace('~', "~0").replace('/', "~1")).collect(),
        Value::Array(items) if !items.is_empty() => vec!["0".into()],
        _ => return,
    };
    for child in children {
        let path = format!("{pointer}/{child}");
        let mut removed = root.clone();
        let parent = removed.pointer_mut(pointer).expect("parent exists");
        match parent {
            Value::Object(map) => {
                map.remove(&child.replace("~1", "/").replace("~0", "~"));
            }
            Value::Array(items) => {
                items.remove(0);
            }
            _ => {}
        }
        out.push((format!("{path} removed"), removed));
        for odd in odd_values() {
            let mut changed = root.clone();
            *changed.pointer_mut(&path).expect("field exists") = odd.clone();
            out.push((format!("{path} = {odd}"), changed));
        }
        if depth > 1 {
            variants_under(root, &path, depth - 1, out);
        }
    }
}

fn variants(root: &Value, pointer: &str, depth: usize) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for odd in odd_values() {
        let mut changed = root.clone();
        if let Some(node) = changed.pointer_mut(pointer) {
            *node = odd.clone();
            out.push((format!("{pointer} = {odd}"), changed));
        }
    }
    variants_under(root, pointer, depth, &mut out);
    out
}

fn event(t: &str, s: u64, d: Value) -> Value {
    json!({ "op": 0, "t": t, "s": s, "d": d })
}

fn user(id: &str, name: &str) -> Value {
    json!({ "id": id, "username": name, "global_name": name.to_uppercase(), "avatar": null, "discriminator": "0", "public_flags": 0 })
}

fn message(id: &str, channel: &str, guild: Option<&str>, author: &str, content: &str) -> Value {
    let mut m = json!({
        "id": id,
        "channel_id": channel,
        "type": 0,
        "content": content,
        "author": user(author, "friend"),
        "mentions": [user(ME, "me")],
        "mention_roles": [],
        "mention_everyone": false,
        "attachments": [{
            "id": ATTACHMENT, "filename": "cat.png", "size": 1000, "content_type": "image/png", "width": 10, "height": 10,
            "url": format!("https://cdn.discordapp.com/attachments/{channel}/{ATTACHMENT}/cat.png?ex=1&is=2&hm=3"),
            "proxy_url": format!("https://media.discordapp.net/attachments/{channel}/{ATTACHMENT}/cat.png?ex=1&is=2&hm=3"),
        }],
        "embeds": [{
            "type": "video", "url": "https://www.youtube.com/watch?v=aaaaaaaaaaa", "title": "A video",
            "thumbnail": { "url": "https://i.ytimg.com/vi/aaaaaaaaaaa/hqdefault.jpg", "width": 480, "height": 360 },
            "provider": { "name": "YouTube" },
        }],
        "sticker_items": [{ "id": STICKER, "name": "wave", "format_type": 1 }],
        "components": [],
        "timestamp": "2024-06-01T12:00:00.000000+00:00",
        "edited_timestamp": null,
        "flags": 0,
        "tts": false,
        "pinned": false,
        "nonce": "1",
        "message_reference": { "message_id": MSG0, "channel_id": channel },
        "referenced_message": {
            "id": MSG0, "channel_id": channel, "content": "earlier", "author": user(ME, "me"),
            "attachments": [], "embeds": [], "mentions": [],
        },
    });
    if let Some(guild) = guild {
        m["guild_id"] = json!(guild);
        m["member"] = json!({ "roles": [ROLE], "nick": "Buddy", "joined_at": "2024-01-01T00:00:00+00:00" });
    }
    m
}

fn full_guild(id: &str) -> Value {
    json!({
        "id": id, "name": "Test server", "owner_id": FRIEND, "icon": null, "features": [],
        "verification_level": 1, "vanity_url_code": null, "description": null, "banner": null,
        "roles": [
            { "id": id, "name": "@everyone", "permissions": "1024", "position": 0, "color": 0 },
            { "id": ROLE, "name": "Mods", "permissions": "8", "position": 1, "color": 0 },
        ],
        "channels": [
            { "id": TEXT, "type": 0, "name": "general", "position": 0, "permission_overwrites": [] },
            { "id": HIDDEN, "type": 0, "name": "secret", "position": 1,
              "permission_overwrites": [{ "id": id, "type": 0, "allow": "0", "deny": "1024" }] },
            { "id": VOICE, "type": 2, "name": "Voice", "position": 2, "permission_overwrites": [] },
        ],
        "emojis": [{ "id": EMOJI, "name": "blob", "animated": false, "available": true }],
        "stickers": [{ "id": STICKER, "name": "wave", "format_type": 1 }],
        "members": [{ "user": user(ME, "me"), "roles": [ROLE], "nick": "me", "communication_disabled_until": null }],
        "voice_states": [{ "user_id": FRIEND, "channel_id": VOICE, "session_id": "x" }],
        "threads": [],
        "member_count": 3,
        "joined_at": "2024-01-01T00:00:00+00:00",
    })
}

fn ready() -> Value {
    let mut me = user(ME, "me");
    me["premium_type"] = json!(0);
    let mut guild = json!({
        "id": GUILD, "data_mode": "full", "properties": full_guild(GUILD),
        "lazy": true, "member_count": 3, "joined_at": "2024-01-01T00:00:00+00:00",
    });
    for key in ["roles", "channels", "emojis", "stickers", "members", "voice_states", "threads"] {
        guild[key] = full_guild(GUILD)[key].clone();
    }
    event(
        "READY",
        1,
        json!({
            "v": 9,
            "session_id": "session",
            "user": me,
            "users": [user(FRIEND, "friend"), user(OTHER, "other")],
            "private_channels": [
                { "id": DM, "type": 1, "recipient_ids": [FRIEND], "last_message_id": MSG0, "flags": 0 },
                { "id": GROUP, "type": 3, "recipient_ids": [FRIEND, OTHER], "name": null, "owner_id": FRIEND, "icon": null },
            ],
            "relationships": [{ "id": FRIEND, "type": 1, "user_id": FRIEND, "nickname": null, "since": "2024-01-01T00:00:00+00:00" }],
            "guilds": [
                { "id": PARTIAL_GUILD, "data_mode": "partial",
                  "partial_updates": { "channels": [], "deleted_channel_ids": [], "roles": [], "deleted_role_ids": [] },
                  "members": [{ "user": user(ME, "me"), "roles": [] }], "voice_states": [], "threads": [] },
                guild,
            ],
            "sessions": [{ "session_id": "session", "client_info": { "client": "desktop", "os": "windows", "version": 0 }, "status": "online", "activities": [] }],
            "read_state": { "entries": [{ "id": TEXT, "last_message_id": MSG0, "mention_count": 0 }], "partial": false, "version": 1 },
            "user_guild_settings": { "entries": [], "partial": false, "version": 1 },
            "merged_members": [[{ "user_id": ME, "roles": [] }], [{ "user_id": ME, "roles": [ROLE] }]],
            "country_code": "FR",
            "experiments": [],
            "guild_experiments": [],
        }),
    )
}

/// Events in the order a session could see them.
fn gateway_samples() -> Vec<(&'static str, Value)> {
    let friend_presence = json!({
        "user": { "id": FRIEND }, "status": "online",
        "client_status": { "desktop": "online", "mobile": "idle" },
        "activities": [{ "name": "Spotify", "type": 2, "details": "Song", "state": "Artist", "timestamps": { "start": 1700000000000u64 } }],
    });
    let member = json!({ "user": user(FRIEND, "friend"), "roles": [], "nick": null, "presence": friend_presence });
    let mut own = message(MSG3, GROUP, None, ME, "my own message");
    own["author"] = user(ME, "me");
    let mut edit = message(MSG1, TEXT, Some(GUILD), FRIEND, "hello, edited");
    edit["edited_timestamp"] = json!("2024-06-01T12:05:00.000000+00:00");
    vec![
        ("READY", ready()),
        (
            "READY_SUPPLEMENTAL",
            event(
                "READY_SUPPLEMENTAL",
                2,
                json!({
                    "merged_presences": {
                        "friends": [{ "user_id": FRIEND, "status": "online", "client_status": { "desktop": "online" }, "activities": [] }],
                        "guilds": [[], [{ "user_id": OTHER, "status": "dnd", "client_status": { "web": "dnd" }, "activities": [] }]],
                    },
                    "merged_members": [[], []],
                    "lazy_private_channels": [],
                    "guilds": [{ "id": PARTIAL_GUILD, "voice_states": [] }, { "id": GUILD, "voice_states": [] }],
                }),
            ),
        ),
        (
            "MESSAGE_CREATE guild",
            event(
                "MESSAGE_CREATE",
                3,
                message(
                    MSG1,
                    TEXT,
                    Some(GUILD),
                    FRIEND,
                    &format!("hello ||secret|| <@{ME}> https://discord.com/channels/{GUILD}/{TEXT}/{MSG0}"),
                ),
            ),
        ),
        ("MESSAGE_CREATE dm", event("MESSAGE_CREATE", 4, message(MSG2, DM, None, FRIEND, "a reply in a DM"))),
        ("MESSAGE_CREATE own", event("MESSAGE_CREATE", 5, own)),
        ("MESSAGE_UPDATE", event("MESSAGE_UPDATE", 6, edit)),
        (
            "MESSAGE_UPDATE embeds only",
            event("MESSAGE_UPDATE", 7, json!({ "id": MSG1, "channel_id": TEXT, "guild_id": GUILD, "embeds": [] })),
        ),
        (
            "TYPING_START dm",
            event("TYPING_START", 8, json!({ "channel_id": DM, "user_id": FRIEND, "timestamp": 1700000000 })),
        ),
        (
            "TYPING_START guild",
            event(
                "TYPING_START",
                9,
                json!({ "channel_id": TEXT, "guild_id": GUILD, "user_id": OTHER, "timestamp": 1700000000,
                        "member": { "user": user(OTHER, "other"), "roles": [], "nick": null } }),
            ),
        ),
        ("PRESENCE_UPDATE", event("PRESENCE_UPDATE", 10, friend_presence.clone())),
        (
            "GUILD_MEMBER_LIST_UPDATE",
            event(
                "GUILD_MEMBER_LIST_UPDATE",
                11,
                json!({
                    "guild_id": GUILD, "id": "everyone", "member_count": 3, "online_count": 2,
                    "groups": [{ "id": "online", "count": 2 }],
                    "ops": [
                        { "op": "SYNC", "range": [0, 99], "items": [{ "group": { "id": "online", "count": 2 } }, { "member": member }] },
                        { "op": "UPDATE", "index": 1, "item": { "member": member } },
                        { "op": "DELETE", "index": 1 },
                    ],
                }),
            ),
        ),
        (
            "GUILD_MEMBERS_CHUNK",
            event(
                "GUILD_MEMBERS_CHUNK",
                12,
                json!({
                    "guild_id": GUILD, "chunk_index": 0, "chunk_count": 1,
                    "members": [{ "user": user(OTHER, "other"), "roles": [], "nick": "O" }],
                    "presences": [{ "user": { "id": OTHER }, "status": "online", "client_status": { "web": "online" } }],
                }),
            ),
        ),
        (
            "CHANNEL_CREATE",
            event(
                "CHANNEL_CREATE",
                13,
                json!({ "id": NEW_GROUP, "type": 3, "recipients": [user(FRIEND, "friend")], "name": "new group", "owner_id": ME }),
            ),
        ),
        (
            "CHANNEL_UPDATE",
            event(
                "CHANNEL_UPDATE",
                14,
                json!({ "id": TEXT, "type": 0, "guild_id": GUILD, "name": "general-2", "permission_overwrites": [] }),
            ),
        ),
        (
            "CHANNEL_RECIPIENT_ADD",
            event("CHANNEL_RECIPIENT_ADD", 15, json!({ "channel_id": GROUP, "user": user(OTHER, "other") })),
        ),
        (
            "CHANNEL_RECIPIENT_REMOVE",
            event("CHANNEL_RECIPIENT_REMOVE", 16, json!({ "channel_id": NEW_GROUP, "user": user(ME, "me") })),
        ),
        ("CHANNEL_DELETE", event("CHANNEL_DELETE", 17, json!({ "id": NEW_GROUP, "type": 3 }))),
        (
            "SESSIONS_REPLACE",
            event(
                "SESSIONS_REPLACE",
                18,
                json!([
                    { "session_id": "session", "client_info": { "client": "desktop", "os": "windows" }, "status": "online",
                      "activities": [{ "name": "A game", "type": 0 }] },
                    { "session_id": "other", "client_info": { "client": "mobile", "os": "android" }, "status": "online", "activities": [] },
                ]),
            ),
        ),
        (
            "VOICE_STATE_UPDATE",
            event(
                "VOICE_STATE_UPDATE",
                19,
                json!({ "guild_id": GUILD, "channel_id": VOICE, "user_id": ME, "session_id": "session",
                        "member": { "user": user(ME, "me"), "roles": [] } }),
            ),
        ),
        ("MESSAGE_ACK", event("MESSAGE_ACK", 20, json!({ "channel_id": TEXT, "message_id": MSG1, "version": 2 }))),
        ("GUILD_CREATE", event("GUILD_CREATE", 21, full_guild(NEW_GUILD))),
        (
            "GUILD_UPDATE",
            event("GUILD_UPDATE", 22, json!({ "id": GUILD, "guild_id": GUILD, "name": "Renamed", "owner_id": OTHER })),
        ),
        ("GUILD_EMOJIS_UPDATE", event("GUILD_EMOJIS_UPDATE", 23, json!({ "guild_id": GUILD, "emojis": [] }))),
        ("GUILD_STICKERS_UPDATE", event("GUILD_STICKERS_UPDATE", 24, json!({ "guild_id": GUILD, "stickers": [] }))),
        (
            "THREAD_CREATE",
            event(
                "THREAD_CREATE",
                25,
                json!({ "id": THREAD, "guild_id": GUILD, "parent_id": TEXT, "type": 11, "name": "a thread",
                        "owner_id": FRIEND, "newly_created": true }),
            ),
        ),
        (
            "RELATIONSHIP_ADD",
            event(
                "RELATIONSHIP_ADD",
                26,
                json!({ "id": OTHER, "type": 1, "user": user(OTHER, "other"), "nickname": null }),
            ),
        ),
        ("RELATIONSHIP_REMOVE", event("RELATIONSHIP_REMOVE", 27, json!({ "id": FRIEND, "type": 1 }))),
        ("MESSAGE_DELETE", event("MESSAGE_DELETE", 28, json!({ "id": MSG1, "channel_id": TEXT, "guild_id": GUILD }))),
        (
            "MESSAGE_DELETE_BULK",
            event("MESSAGE_DELETE_BULK", 29, json!({ "ids": [MSG2, MSG3, MSG0], "channel_id": DM })),
        ),
        ("GUILD_DELETE", event("GUILD_DELETE", 30, json!({ "id": NEW_GUILD, "unavailable": false }))),
        ("INTERACTION_CREATE", event("INTERACTION_CREATE", 31, json!({ "id": "1", "nonce": "2" }))),
        ("HELLO", json!({ "op": 10, "d": { "heartbeat_interval": 41250 } })),
        ("HEARTBEAT_ACK", json!({ "op": 11, "d": null })),
    ]
}

/// Every mod on (except the narrator, which would speak), with options that
/// make them do something.
fn app_with_every_mod() -> Arc<App> {
    let app = App::for_tests();
    for m in Mod::all().filter(|m| m.id() != "narrator") {
        settings::set_mod(&app, m, true);
    }
    settings::update(&app, |c| {
        c.keywords.words = vec!["hello".into(), "/sec(ret)?/".into()];
        c.local_names.names = vec![format!("{FRIEND}: Bestie")];
        c.text_replace.rules = vec!["hello => hi".into(), "/w(or)ld/ => $1".into()];
        c.tags.tags = vec!["sig: — sent with cinder".into()];
        c.online_alerts.people = vec![format!("{FRIEND}  # Friend"), OTHER.to_string()];
        c.filters.rules = vec![
            "secret => spoiler".into(),
            "/sp[a]m/ => hide".into(),
            "hello => notify".into(),
            "world => ***".into(),
            "friend => mark".into(),
        ];
        // Some mods off in one server and one chat: the per-server lookups run too.
        c.per_server.off =
            vec![format!("{GUILD}: spoilers, logger  # Test server"), format!("{DM}: keywords, dearrow")];
    });
    app
}

/// Gives `event` to the mods. Returns a description of what went wrong.
fn feed(app: &Arc<App>, event: &Value) -> Result<(), String> {
    let crashes = app.safe.crashes_seen();
    let out = on_gateway_payload(app, serde_json::to_vec(event).unwrap());
    if app.safe.crashes_seen() != crashes {
        // Safe mode would hide the next problems.
        app.safe.leave();
        return Err("a mod crashed".into());
    }
    for payload in out.payloads {
        let v: Value = serde_json::from_slice(&payload).map_err(|e| format!("invalid JSON sent to Phoenix: {e}"))?;
        if v.get("op").is_none() {
            return Err(format!("payload without op: {v}"));
        }
    }
    Ok(())
}

/// Runs `f` in a Tokio runtime, as cinder does: mods may start background
/// work, which never runs here (no network in tests).
fn in_runtime(f: impl FnOnce()) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async { f() });
}

#[test]
fn gateway_events_never_crash_the_mods() {
    in_runtime(|| {
        let app = app_with_every_mod();
        let samples = gateway_samples();
        let mut failures = Vec::new();
        let mut runs = 0;
        for (name, sample) in &samples {
            if let Err(e) = feed(&app, sample) {
                failures.push(format!("{name}: {e}"));
            }
            for (change, changed) in variants(sample, "/d", 3) {
                runs += 1;
                if let Err(e) = feed(&app, &changed) {
                    failures.push(format!("{name} with {change}: {e}"));
                }
            }
            // The session goes on with the event as Discord sends it.
            let _ = feed(&app, sample);
        }
        assert!(runs > 1000, "only {runs} variants");
        assert!(
            failures.is_empty(),
            "{} problem(s), first ones:\n{}",
            failures.len(),
            failures[..failures.len().min(15)].join("\n")
        );
        assert!(!app.safe.is_active());
    });
}

#[test]
fn payloads_from_phoenix_never_crash_the_mods() {
    in_runtime(|| {
        let app = app_with_every_mod();
        let identify = json!({ "op": 2, "d": {
            "token": "not-a-token", "capabilities": 16381, "compress": false,
            "properties": { "os": "Windows", "browser": "Discord Client" },
            "presence": { "status": "online", "since": 0, "activities": [], "afk": false },
            "client_state": { "guild_versions": { GUILD: 1 } },
        }});
        let presence = json!({ "op": 3, "d": {
            "status": "idle", "since": 0, "afk": true,
            "activities": [{ "name": "Custom Status", "type": 4, "state": "hi" }],
        }});
        let mut failures = Vec::new();
        for sample in [identify, presence] {
            let mut all = variants(&sample, "/d", 3);
            all.push(("as sent".into(), sample.clone()));
            for (change, changed) in all {
                let crashes = app.safe.crashes_seen();
                let text = changed.to_string();
                if let Some(out) = crate::plugins::from_phoenix(&app, &text) {
                    if serde_json::from_str::<Value>(&out).is_err() {
                        failures.push(format!("op {} with {change}: invalid JSON to Discord", sample["op"]));
                    }
                }
                if app.safe.crashes_seen() != crashes {
                    app.safe.leave();
                    failures.push(format!("op {} with {change}: a mod crashed", sample["op"]));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

#[test]
fn api_answers_never_crash_the_mods() {
    in_runtime(|| {
        let app = app_with_every_mod();
        for (name, sample) in gateway_samples().iter().take(3) {
            feed(&app, sample).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let messages = json!([
            message(MSG1, TEXT, Some(GUILD), FRIEND, "hello ||secret||"),
            message(MSG2, TEXT, Some(GUILD), OTHER, "second"),
        ]);
        let profile = json!({
            "user": user(FRIEND, "friend"),
            "user_profile": { "bio": "hi", "theme_colors": [1, 2], "accent_color": null, "banner": null },
            "guild_member_profile": null,
            "mutual_guilds": [{ "id": GUILD, "nick": null }],
            "mutual_friends_count": 0,
            "premium_type": 0,
        });
        let index = json!({ "applications": [], "application_commands": [], "version": "1" });
        let outgoing = json!({
            "content": "hello :blob: https://example.com/?utm_source=x&id=1 <t:1700000000:R>",
            "nonce": "1", "tts": false, "flags": 0,
            "message_reference": { "message_id": MSG1, "channel_id": TEXT },
            "allowed_mentions": { "parse": ["users"], "replied_user": true },
            "sticker_ids": [STICKER],
        });
        let mut json_headers = HeaderMap::new();
        json_headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());

        type Patcher<'a> = Box<dyn Fn(&[u8]) -> Option<Vec<u8>> + 'a>;
        let patchers: Vec<(&str, Value, Patcher)> = vec![
            (
                "message list (logger)",
                messages.clone(),
                Box::new(|b| {
                    message_logger::patch_message_list(&app, TEXT.parse().unwrap(), Some("limit=50"), b).ok().flatten()
                }),
            ),
            ("message list (received)", messages, Box::new(|b| received::patch_message_list(&app, b))),
            (
                "profile (groups)",
                profile.clone(),
                Box::new(|b| mutual_groups::patch_profile(&app, FRIEND.parse().unwrap(), b).ok().flatten()),
            ),
            ("profile (received)", profile, Box::new(|b| received::patch_profile(&app, FRIEND.parse().unwrap(), b))),
            ("command index", index, Box::new(discord_app::patch_command_index)),
            (
                "public applications",
                json!([{ "id": "1", "name": "an app" }]),
                Box::new(|b| discord_app::patch_public_applications(Some("application_ids=1337000000000000001"), b)),
            ),
            (
                "message sent",
                outgoing,
                Box::new(|b| {
                    let out =
                        outgoing::rewrite(&app, &json_headers, Bytes::copy_from_slice(b), Some(TEXT.parse().unwrap()));
                    Some(out.to_vec())
                }),
            ),
        ];

        let mut failures = Vec::new();
        for (name, sample, patch) in &patchers {
            let mut all = variants(sample, "", 3);
            all.push(("as sent".into(), sample.clone()));
            for (change, changed) in all {
                let body = serde_json::to_vec(&changed).unwrap();
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| patch(&body))) {
                    Err(_) => {
                        app.clear_poison();
                        failures.push(format!("{name} with {change}: crashed"));
                    }
                    Ok(Some(out)) if serde_json::from_slice::<Value>(&out).is_err() => {
                        failures.push(format!("{name} with {change}: invalid JSON"));
                    }
                    Ok(_) => {}
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} problem(s), first ones:\n{}",
            failures.len(),
            failures[..failures.len().min(15)].join("\n")
        );
    });
}

#[test]
fn sent_messages_get_no_fields_they_did_not_have() {
    in_runtime(|| {
        let app = app_with_every_mod();
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let body = serde_json::to_vec(&json!({ "content": "hello world", "nonce": "1" })).unwrap();
        let out = outgoing::rewrite(&app, &headers, Bytes::from(body), Some(TEXT.parse().unwrap()));
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_ne!(v["content"], "hello world", "the text mods ran");
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["content", "nonce"]);
    });
}
