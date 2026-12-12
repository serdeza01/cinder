//! cinder's buttons in Discord.
//!
//! Nobody remembers chat commands, and Phoenix's menus cannot be extended. But
//! Phoenix shows the apps a user has added, with their slash commands, their
//! entries in the right-click menu (Apps) and the buttons of their messages.
//! So cinder adds a local app, "cinder", to the list Phoenix downloads
//! (`/users/@me/application-command-index`) and answers its interactions
//! itself: the requests never reach Discord, and the answers are messages that
//! only you can see, with buttons.
//!
//! - `/cinder menu` opens a panel: pick a category, click a mod to turn it on
//!   or off, or use the quick actions.
//! - Right-click a message → Apps → cinder: actions on that message.
//! - Right-click a user → Apps → cinder: actions on that person.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use regex::Regex;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::plugins::actions;
use crate::plugins::commands::{self, next_snowflake, now_rfc3339};
use crate::plugins::reminders::{self, Draft, Reminder};
use crate::plugins::rich_ui;
use crate::settings::catalog::{OptKind, OptionInfo};
use crate::settings::{self, scopes, Category, Mod};
use crate::state::App;
use crate::update;
use crate::util::snowflake;

/// The app's id: a made-up snowflake that no real app uses.
pub const APP_ID: u64 = 1_337_000_000_000_000_001;
/// Looks like a Discord image hash; cinder serves the picture itself. Change
/// it with the logo: Phoenix keeps pictures by their address.
pub const ICON_HASH: &str = "c1de7e3b0e5f4a7c9d2b1a0f8e6c4d22";
const COMMANDS_VERSION: u64 = 1_337_000_000_000_000_100;

const CHAT_INPUT: u64 = 1;
const USER_COMMAND: u64 = 2;
const MESSAGE_COMMAND: u64 = 3;

// Interaction kinds sent by Phoenix.
const APPLICATION_COMMAND: u64 = 2;
const MESSAGE_COMPONENT: u64 = 3;
const MODAL_SUBMIT: u64 = 5;

// Button styles.
const PRIMARY: u64 = 1;
const SECONDARY: u64 = 2;
const SUCCESS: u64 = 3;
const DANGER: u64 = 4;
const LINK_BUTTON: u64 = 5;

/// Only you see the message.
const EPHEMERAL: u64 = 64;
/// Mods per page of a rich panel (Discord allows 40 components a message).
const PAGE: usize = 8;

/// Right-click a message → Apps.
pub const FORGET_MESSAGE: &str = "Forget its history";
pub const TRANSLATE: &str = "Translate";
pub const VIEW_RAW: &str = "View raw";
pub const SHOW_PREVIEWS: &str = "Show link previews";
pub const REMIND_ME: &str = "Remind me";
/// Right-click a user → Apps.
pub const SET_NICKNAME: &str = "Set my nickname for them";
pub const PERMISSIONS: &str = "Server permissions";
pub const WRITE_REVIEW: &str = "Write a ReviewDB review";
pub const ONLINE_ALERTS: &str = "Online alerts";

/// The app as listed with the commands.
fn application() -> Value {
    json!({
        "id": APP_ID.to_string(),
        "name": "cinder",
        "description": "Mods for Discord Phoenix. Runs on your computer: nothing is sent to Discord.",
        "icon": ICON_HASH,
        "bot_id": APP_ID.to_string(),
        "flags": "0",
    })
}

/// The app's "bot", author of its messages.
fn bot_user() -> Value {
    json!({
        "id": APP_ID.to_string(),
        "username": "cinder",
        "global_name": "cinder",
        "avatar": ICON_HASH,
        "discriminator": "0000",
        "public_flags": 0,
        "bot": true,
    })
}

fn sub(name: &str, description: &str, options: Value) -> Value {
    json!({ "type": 1, "name": name, "description": description, "options": options })
}

fn choice(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value })
}

/// Every command of the app (built once).
fn commands() -> &'static [Value] {
    static COMMANDS: OnceLock<Vec<Value>> = OnceLock::new();
    COMMANDS.get_or_init(|| {
        let defs: Vec<(u64, &str, &str, Value)> = vec![
            (
                CHAT_INPUT,
                "cinder",
                "cinder: turn mods on or off and run actions",
                json!([
                    sub("menu", "Open the cinder menu: every mod, with buttons", json!([])),
                    sub(
                        "clear",
                        "Forget the deleted and edited messages kept by cinder",
                        json!([{
                            "type": 3, "name": "where", "description": "Which chats", "required": false,
                            "choices": [choice("This chat", "here"), choice("Every chat", "everywhere")],
                        }]),
                    ),
                    sub("settings", "Open every option of cinder in your browser", json!([])),
                    sub("readall", "Mark every server channel as read", json!([])),
                    sub("snipe", "Show the last deleted message of this chat", json!([])),
                    sub("server", "Facts about this server", json!([])),
                    sub("top", "Jump to the first message of this channel", json!([])),
                    sub("tags", "List your tags (type ;;name in a message to insert one)", json!([])),
                    sub("invite", "Create a friend invite link (only you see it)", json!([])),
                    sub("spotify", "Share the Spotify track you are listening to in this chat", json!([])),
                    sub(
                        "activity",
                        "Show an activity of your choice (without a name: stop it)",
                        json!([
                            { "type": 3, "name": "name", "description": "What you do (Minecraft…)", "required": false, "max_length": 128 },
                            { "type": 3, "name": "kind", "description": "Playing, Listening to…", "required": false,
                              "choices": [choice("Playing", "playing"), choice("Listening to", "listening"), choice("Watching", "watching"), choice("Competing in", "competing")] },
                            { "type": 3, "name": "details", "description": "First line", "required": false, "max_length": 128 },
                            { "type": 3, "name": "state", "description": "Second line", "required": false, "max_length": 128 },
                        ]),
                    ),
                    sub("reminders", "Your reminders (right-click a message → Apps → cinder → Remind me)", json!([])),
                    sub("help", "What cinder does and how to use it", json!([])),
                ]),
            ),
            (MESSAGE_COMMAND, FORGET_MESSAGE, "", json!([])),
            (MESSAGE_COMMAND, TRANSLATE, "", json!([])),
            (MESSAGE_COMMAND, VIEW_RAW, "", json!([])),
            (MESSAGE_COMMAND, SHOW_PREVIEWS, "", json!([])),
            (USER_COMMAND, SET_NICKNAME, "", json!([])),
            (USER_COMMAND, PERMISSIONS, "", json!([])),
            (USER_COMMAND, WRITE_REVIEW, "", json!([])),
            // Added last: the ids of the others stay the same.
            (MESSAGE_COMMAND, REMIND_ME, "", json!([])),
            (USER_COMMAND, ONLINE_ALERTS, "", json!([])),
        ];
        defs.into_iter()
            .enumerate()
            .map(|(i, (kind, name, description, options))| {
                let mut cmd = json!({
                    "id": (APP_ID + 1 + i as u64).to_string(),
                    "type": kind,
                    "application_id": APP_ID.to_string(),
                    "version": COMMANDS_VERSION.to_string(),
                    "name": name,
                    "description": description,
                    "dm_permission": true,
                    "contexts": [0, 1, 2],
                    "integration_types": [1],
                });
                if kind == CHAT_INPUT {
                    cmd["options"] = options;
                }
                cmd
            })
            .collect()
    })
}

/// Adds the app and its commands to the list of apps Phoenix downloads.
pub fn patch_command_index(body: &[u8]) -> Option<Vec<u8>> {
    let mut index: Value = serde_json::from_slice(body).ok()?;
    let apps = index.get_mut("applications")?.as_array_mut()?;
    if apps.iter().any(|a| snowflake(&a["id"]) == Some(APP_ID)) {
        return None;
    }
    apps.push(application());
    index.get_mut("application_commands")?.as_array_mut()?.extend(commands().iter().cloned());
    serde_json::to_vec(&index).ok()
}

/// Phoenix asks for details about apps by id: answers for cinder's.
pub fn patch_public_applications(query: Option<&str>, body: &[u8]) -> Option<Vec<u8>> {
    if !query.is_some_and(|q| q.contains(&APP_ID.to_string())) {
        return None;
    }
    let mut list: Value = serde_json::from_slice(body).ok()?;
    let mut app = application();
    app["summary"] = json!("");
    app["type"] = Value::Null;
    app["bot"] = bot_user();
    app["flags"] = json!(0);
    list.as_array_mut()?.push(app);
    serde_json::to_vec(&list).ok()
}

/// Is this CDN path the picture of the app or of its bot?
pub fn is_icon_path(path: &str) -> bool {
    let id = APP_ID.to_string();
    ["/app-icons/", "/avatars/"].iter().any(|p| path.strip_prefix(p).is_some_and(|rest| rest.starts_with(&id)))
}

/// The app's picture: cinder's logo, as a PNG.
pub fn icon_png() -> Bytes {
    Bytes::from_static(crate::tray::LOGO_PNG)
}

/// The JSON of an interaction request (sent as JSON or as multipart with a
/// `payload_json` part).
pub fn interaction_payload(content_type: &str, body: &[u8]) -> Option<Value> {
    if content_type.starts_with("multipart/form-data") {
        let text = String::from_utf8_lossy(body);
        let start = text.find("name=\"payload_json\"")?;
        let rest = &text[start..];
        let body_start = rest.find("\r\n\r\n").map(|i| i + 4).or_else(|| rest.find("\n\n").map(|i| i + 2))?;
        let rest = &rest[body_start..];
        let end = rest.find("\r\n--").or_else(|| rest.find("\n--")).unwrap_or(rest.len());
        return serde_json::from_str(&rest[..end]).ok();
    }
    serde_json::from_slice(body).ok()
}

pub fn is_ours(payload: &Value) -> bool {
    snowflake(&payload["application_id"]) == Some(APP_ID)
}

/// What an interaction shows.
#[derive(Default)]
struct View {
    content: String,
    components: Vec<Value>,
    embeds: Vec<Value>,
    /// The same view as a rich panel (see [`rich_ui`]). Empty: the classic
    /// view in a box, unless it has embeds.
    rich: Vec<Value>,
}

impl View {
    fn text(content: impl Into<String>) -> Self {
        View { content: content.into(), ..Default::default() }
    }
}

enum Reply {
    /// A new message only you can see.
    Message(View),
    /// The message with the clicked button changes.
    Update(View),
    /// A window with text fields.
    Modal { custom_id: String, title: String, components: Vec<Value> },
}

/// Answers an interaction with cinder's app, as Discord would: the
/// interaction is acknowledged, the answer arrives on the gateway.
pub fn handle(app: &Arc<App>, payload: Value) {
    let app = app.clone();
    tokio::spawn(async move {
        let id = next_snowflake().to_string();
        let nonce = payload["nonce"].clone();
        // Let Phoenix get the HTTP answer first.
        tokio::time::sleep(Duration::from_millis(30)).await;
        app.inject("INTERACTION_CREATE", json!({ "id": id, "nonce": nonce }));
        let reply = respond(&app, &payload).await;
        let channel_id = snowflake(&payload["channel_id"]).unwrap_or_default();
        match reply {
            Reply::Message(view) => {
                let mut msg = message(&app, &payload, &id, channel_id, next_snowflake(), &view);
                // The nonce of the command: Phoenix replaces its "is thinking…"
                // message with this one instead of showing both.
                msg["nonce"] = nonce.clone();
                app.inject("MESSAGE_CREATE", msg);
            }
            Reply::Update(view) => match snowflake(&payload["message_id"]) {
                Some(message_id) => {
                    let msg = message(&app, &payload, &id, channel_id, message_id, &view);
                    app.inject("MESSAGE_UPDATE", msg);
                }
                None => warn!("cinder app: a button without its message"),
            },
            Reply::Modal { custom_id, title, components } => {
                let mut modal = json!({
                    "id": id,
                    "nonce": nonce,
                    "channel_id": channel_id.to_string(),
                    "application": application(),
                    "custom_id": custom_id,
                    "title": title,
                    "components": components,
                });
                if let Some(guild) = payload["guild_id"].as_str() {
                    modal["guild_id"] = json!(guild);
                }
                app.inject("INTERACTION_MODAL_CREATE", modal);
            }
        }
        app.inject("INTERACTION_SUCCESS", json!({ "id": id, "nonce": nonce }));
    });
}

/// A message of the app, only visible to you (ephemeral).
fn message(app: &App, payload: &Value, interaction_id: &str, channel_id: u64, id: u64, view: &View) -> Value {
    let me = app.session.lock().unwrap().self_user.clone().unwrap_or_else(|| json!({ "id": "0", "username": "you" }));
    let command_type = payload["data"]["type"].as_u64().unwrap_or(CHAT_INPUT);
    // "cinder menu": the command and its subcommand, as Phoenix shows it.
    let data = &payload["data"];
    let mut name = data["name"].as_str().unwrap_or("cinder").to_string();
    let mut option = &data["options"][0];
    while matches!(option["type"].as_u64(), Some(1 | 2)) {
        name.push(' ');
        name.push_str(option["name"].as_str().unwrap_or_default());
        option = &option["options"][0];
    }
    let name = name.as_str();
    let (content, embeds, components, flags) = match rich_layout(app, view) {
        Some(panel) => (String::new(), Vec::new(), panel, EPHEMERAL | rich_ui::IS_COMPONENTS_V2),
        None => (view.content.clone(), view.embeds.clone(), view.components.clone(), EPHEMERAL),
    };
    let mut msg = json!({
        "id": id.to_string(),
        "channel_id": channel_id.to_string(),
        "type": if command_type == CHAT_INPUT { 20 } else { 23 },
        "content": content,
        "author": bot_user(),
        "attachments": [],
        "embeds": embeds,
        "mentions": [],
        "mention_roles": [],
        "mention_everyone": false,
        "pinned": false,
        "tts": false,
        "timestamp": now_rfc3339(),
        "edited_timestamp": null,
        "flags": flags,
        "components": components,
        "application_id": APP_ID.to_string(),
        "webhook_id": APP_ID.to_string(),
        "interaction": { "id": interaction_id, "type": APPLICATION_COMMAND, "name": name, "user": me },
        "interaction_metadata": {
            "id": interaction_id,
            "type": APPLICATION_COMMAND,
            "name": name,
            "command_type": command_type,
            "user": me,
            "authorizing_integration_owners": { "1": me["id"] },
        },
    });
    if let Some(guild) = payload["guild_id"].as_str() {
        msg["guild_id"] = json!(guild);
    }
    msg
}

/// The view as a rich panel, numbered, when that layout is on and the panel
/// fits Discord's limits.
fn rich_layout(app: &App, view: &View) -> Option<Vec<Value>> {
    if !app.cfg().general.rich_panels {
        return None;
    }
    let mut panel = if !view.rich.is_empty() {
        view.rich.clone()
    } else if view.embeds.is_empty() {
        rich_ui::simple(&view.content, &view.components)
    } else {
        return None;
    };
    if !rich_ui::fits(&panel) {
        warn!(
            "cinder app: a rich panel over Discord's limits ({} components, {} characters): classic layout",
            rich_ui::count(&panel),
            rich_ui::text_len(&panel)
        );
        return None;
    }
    rich_ui::number(&mut panel);
    Some(panel)
}

fn button(style: u64, label: &str, emoji: &str, custom_id: &str) -> Value {
    let mut b = json!({ "type": 2, "style": style, "label": label, "custom_id": custom_id });
    if !emoji.is_empty() {
        b["emoji"] = json!({ "name": emoji });
    }
    b
}

fn row(components: Vec<Value>) -> Value {
    json!({ "type": 1, "components": components })
}

/// The panel's first page: categories and quick actions.
fn home(app: &App, note: Option<&str>) -> View {
    let cfg = app.cfg();
    let status = app.updates.status();
    let mut content = format!(
        "🔥 **cinder {}** · mods for Discord Phoenix\nPick a category to turn mods on or off. Only you see this message.",
        env!("CARGO_PKG_VERSION")
    );
    // Lines about cinder itself, under the title.
    let mut news = Vec::new();
    if let (true, Some(latest)) = (status.available, &status.latest) {
        news.push(format!("⬆️ cinder **{latest}** is out."));
    }
    let flagged = app.health.flagged(&cfg);
    if !flagged.is_empty() {
        let names: Vec<&str> = flagged.iter().filter_map(|f| Mod::find(&f.id)).map(|m| m.name()).collect();
        news.push(format!("⚠️ May have stopped working: {} (settings page → Health).", names.join(", ")));
    }
    for line in &news {
        content.push_str(&format!("\n{line}"));
    }
    if let Some(note) = note {
        content.push_str(&format!("\n\n{note}"));
    }
    // Each category with how many of its mods are on.
    let categories: Vec<(Category, usize, usize)> = Category::ALL
        .iter()
        .filter_map(|c| {
            let mods: Vec<Mod> = Mod::in_category(*c).collect();
            let on = mods.iter().filter(|m| m.is_on(&cfg)).count();
            (!mods.is_empty()).then_some((*c, on, mods.len()))
        })
        .collect();
    let options: Vec<Value> = categories
        .iter()
        .map(|(c, on, total)| {
            json!({
                "label": c.label(),
                "value": c.id(),
                "description": format!("{on} of {total} on"),
                "emoji": { "name": c.emoji() },
            })
        })
        .collect();
    let mut actions = vec![
        button(SECONDARY, "All options", "⚙️", "cinder:settings"),
        button(SECONDARY, "Read all", "✅", "cinder:readall"),
        button(DANGER, "Forget this chat's history", "🧹", "cinder:clear-here"),
        button(SECONDARY, "Help", "❓", "cinder:help"),
    ];
    if status.available && status.can_install {
        actions.insert(0, button(SUCCESS, "Update cinder", "⬆️", "cinder:update"));
    }
    let more = vec![
        button(SECONDARY, "Turn mods off here only", "📍", "cinder:here"),
        button(SECONDARY, "Reminders", "⏰", "cinder:reminders"),
    ];

    // Rich: a title with the ember, then one section per category.
    let mut parts = vec![rich_ui::section(
        format!("### cinder {}\n-# Mods for Discord Phoenix · only you see this panel", env!("CARGO_PKG_VERSION")),
        rich_ui::cinder_icon(),
    )];
    let mut lines = news;
    lines.extend(note.map(str::to_string));
    if !lines.is_empty() {
        parts.push(rich_ui::text(lines.join("\n")));
    }
    parts.push(rich_ui::separator(true));
    for (c, on, total) in &categories {
        let style = if *on > 0 { PRIMARY } else { SECONDARY };
        parts.push(rich_ui::section(
            format!("{} **{}**\n-# {on} of {total} on", c.emoji(), c.label()),
            button(style, "Open", "", &format!("cinder:cat:{}", c.id())),
        ));
    }
    parts.push(rich_ui::separator(true));
    parts.push(row(actions.clone()));
    parts.push(row(more.clone()));

    View {
        content,
        embeds: Vec::new(),
        components: vec![
            row(vec![json!({
                "type": 3,
                "custom_id": "cinder:category",
                "placeholder": "Choose a category…",
                "options": options,
                "min_values": 1,
                "max_values": 1,
            })]),
            row(actions),
            row(more),
        ],
        rich: vec![rich_ui::container(parts)],
    }
}

/// The page of a rich panel that shows the item at `index`.
fn page_of(index: usize) -> usize {
    index / PAGE
}

/// The number of pages for `len` items, and `page` kept within them.
fn pages(len: usize, page: usize) -> (usize, usize) {
    let count = len.div_ceil(PAGE).max(1);
    (count, page.min(count - 1))
}

/// "Previous" and "Next" buttons, when there is more than one page.
fn page_buttons(page: usize, count: usize, custom_id: impl Fn(usize) -> String) -> Vec<Value> {
    let mut buttons = Vec::new();
    if page > 0 {
        buttons.push(button(SECONDARY, "Previous", "⬅️", &custom_id(page - 1)));
    }
    if page + 1 < count {
        buttons.push(button(SECONDARY, "Next", "➡️", &custom_id(page + 1)));
    }
    buttons
}

/// " · page 2 of 3", or nothing for a single page.
fn page_line(page: usize, count: usize) -> String {
    if count > 1 {
        format!(" · page {} of {count}", page + 1)
    } else {
        String::new()
    }
}

/// A category: one button per mod (green when on). The rich panel shows a
/// section per mod, with its button beside it, `PAGE` mods at a time.
fn category_view(app: &App, category: Category, page: usize, note: Option<&str>) -> View {
    let cfg = app.cfg();
    let mods: Vec<Mod> = Mod::in_category(category).collect();
    let flagged = app.health.flagged(&cfg);
    let (count, page) = pages(mods.len(), page);
    let mut parts = vec![rich_ui::text(format!(
        "### {} {}\n-# Click a button to turn a mod on or off{}",
        category.emoji(),
        category.label(),
        page_line(page, count)
    ))];
    if let Some(note) = note {
        parts.push(rich_ui::text(note));
    }
    parts.push(rich_ui::separator(false));
    for m in mods.iter().skip(page * PAGE).take(PAGE) {
        let on = m.is_on(&cfg);
        let mut line = format!("**{}**\n-# {}", m.name(), m.label());
        if flagged.iter().any(|f| f.id == m.id()) {
            line.push_str("\n-# ⚠️ May have stopped working (settings page → Health)");
        }
        let toggle = button(
            if on { SUCCESS } else { SECONDARY },
            if on { "On" } else { "Off" },
            "",
            &format!("cinder:toggle:{}", m.id()),
        );
        parts.push(rich_ui::section(line, toggle));
    }
    let shown: Vec<Mod> = mods.iter().skip(page * PAGE).take(PAGE).copied().collect();
    if let Some(menu) = options_menu(&shown) {
        parts.push(menu);
    }
    parts.push(rich_ui::separator(false));
    let mut nav = vec![button(SECONDARY, "Back", "◀️", "cinder:home")];
    nav.extend(page_buttons(page, count, |p| format!("cinder:page:{}:{p}", category.id())));
    nav.push(button(SECONDARY, "All options", "⚙️", "cinder:settings"));
    parts.push(row(nav));
    let rich = vec![rich_ui::container(parts)];

    let mut content = format!("{} **{}** · click a mod to turn it on or off\n", category.emoji(), category.label());
    for m in &mods {
        let mark = if m.is_on(&cfg) { "✅" } else { "⬜" };
        content.push_str(&format!("{mark} **{}** · {}\n", m.name(), m.label()));
    }
    if let Some(note) = note {
        content.push_str(&format!("\n{note}"));
    }
    let mut components: Vec<Value> = mods
        .chunks(5)
        .take(4)
        .map(|chunk| {
            row(chunk
                .iter()
                .map(|m| {
                    let on = m.is_on(&cfg);
                    button(
                        if on { SUCCESS } else { SECONDARY },
                        m.name(),
                        if on { "✅" } else { "⬜" },
                        &format!("cinder:toggle:{}", m.id()),
                    )
                })
                .collect())
        })
        .collect();
    if let Some(menu) = options_menu(&mods).filter(|_| components.len() < 4) {
        components.push(menu);
    }
    components.push(row(vec![
        button(SECONDARY, "Back", "◀️", "cinder:home"),
        button(PRIMARY, "All options", "⚙️", "cinder:settings"),
    ]));
    View { content: content.trim_end().to_string(), components, embeds: Vec::new(), rich }
}

/// A menu to open the options of one of these mods (those that have some).
fn options_menu(mods: &[Mod]) -> Option<Value> {
    let entries: Vec<Value> = mods
        .iter()
        .filter(|m| !m.info().options.is_empty())
        .take(25)
        .map(|m| {
            let n = m.info().options.len();
            json!({
                "label": m.name(),
                "value": m.id(),
                "description": format!("{n} option{}", if n == 1 { "" } else { "s" }),
                "emoji": { "name": "⚙️" },
            })
        })
        .collect();
    (!entries.is_empty()).then(|| {
        row(vec![json!({
            "type": 3,
            "custom_id": "cinder:options-of",
            "placeholder": "⚙️ Options of a mod…",
            "options": entries,
            "min_values": 1,
            "max_values": 1,
        })])
    })
}

/// Options never shown in Discord (API keys…).
fn is_secret(path: &str) -> bool {
    let leaf = path.rsplit('.').next().unwrap_or(path);
    leaf.ends_with("key") || leaf.contains("token")
}

/// An option's value, as shown in its mod's panel.
fn option_preview(value: &Value, secret: bool) -> String {
    let quote = |s: &str, width: usize| format!("`{}`", crate::util::one_line(s, width).replace('`', "'"));
    match value {
        Value::String(s) if s.trim().is_empty() => "(empty)".into(),
        Value::Array(items) if items.is_empty() => "(empty)".into(),
        _ if secret => "•••••• (set)".into(),
        Value::String(s) => quote(s, 60),
        Value::Array(items) => {
            let first = items[0].as_str().unwrap_or_default();
            let more = if items.len() > 1 { format!(" and {} more", items.len() - 1) } else { String::new() };
            format!("{}{more}", quote(first, 50))
        }
        Value::Number(n) => format!("**{n}**"),
        other => other.to_string(),
    }
}

/// An option of a mod, by its number in the mod's list.
fn option_of(m: Mod, index: &str) -> Option<(usize, &'static OptionInfo)> {
    let i: usize = index.parse().ok()?;
    m.info().options.get(i).map(|o| (i, o))
}

/// A mod in full: what it does, its On/Off button and its options, each
/// changed right here (buttons, menus, or a window for text and numbers).
fn mod_view(app: &App, m: Mod, page: usize, note: Option<&str>) -> View {
    let cfg = app.cfg();
    let info = m.info();
    let on = m.is_on(&cfg);
    let mut head = format!("### {}\n{}", info.name, info.description);
    if let Some(warning) = info.warning {
        head.push_str(&format!("\n-# ⚠️ {warning}"));
    }
    if app.health.flagged(&cfg).iter().any(|f| f.id == m.id()) {
        head.push_str("\n-# ⚠️ May have stopped working (settings page → Health)");
    }
    let (count, page) = pages(info.options.len(), page);
    let toggle = button(
        if on { SUCCESS } else { SECONDARY },
        if on { "On" } else { "Off" },
        "",
        &format!("cinder:modtoggle:{}:{page}", m.id()),
    );
    let mut parts = vec![rich_ui::section(head, toggle)];
    if let Some(note) = note {
        parts.push(rich_ui::text(note));
    }
    let mut summary = Vec::new();
    if !info.options.is_empty() {
        parts.push(rich_ui::separator(false));
        parts.push(rich_ui::text(format!("**Options**{}", page_line(page, count))));
    }
    for (i, o) in info.options.iter().enumerate() {
        let value = settings::get_option(&cfg, o.path).unwrap_or(Value::Null);
        let secret = is_secret(o.path);
        summary.push(format!(
            "• {}: {}",
            o.label,
            match value {
                Value::Bool(b) =>
                    if b {
                        "on".to_string()
                    } else {
                        "off".to_string()
                    },
                ref v => option_preview(v, secret),
            }
        ));
        if i / PAGE != page {
            continue;
        }
        let id = |kind: &str| format!("cinder:{kind}:{}:{i}", m.id());
        match o.kind {
            OptKind::Bool => {
                let v = value.as_bool().unwrap_or_default();
                let style = if v { SUCCESS } else { SECONDARY };
                parts.push(rich_ui::section(o.label, button(style, if v { "On" } else { "Off" }, "", &id("opt"))));
            }
            OptKind::Select { choices } => {
                let current = value.as_str().unwrap_or_default();
                let entries: Vec<Value> = choices
                    .iter()
                    .take(25)
                    .map(|(v, label)| json!({ "label": label, "value": v, "default": *v == current }))
                    .collect();
                parts.push(rich_ui::text(o.label));
                parts.push(row(vec![json!({
                    "type": 3, "custom_id": id("optsel"), "options": entries, "min_values": 1, "max_values": 1,
                })]));
            }
            _ => parts.push(rich_ui::section(
                format!("{}\n-# {}", o.label, option_preview(&value, secret)),
                button(SECONDARY, "Edit", "✏️", &id("optedit")),
            )),
        }
    }
    let category = info.category;
    let index = Mod::in_category(category).position(|x| x == m).unwrap_or_default();
    let back = button(SECONDARY, "Back", "◀️", &format!("cinder:page:{}:{}", category.id(), page_of(index)));
    let all = button(SECONDARY, "All options", "⚙️", "cinder:settings");
    parts.push(rich_ui::separator(false));
    let mut nav = vec![back.clone()];
    nav.extend(page_buttons(page, count, |p| format!("cinder:modpage:{}:{p}", m.id())));
    nav.push(all.clone());
    parts.push(row(nav));

    // Classic: what it does and its options, changed on the settings page.
    let mut content = format!("**{}** · {}\n{}", info.name, if on { "on" } else { "off" }, info.description);
    if !summary.is_empty() {
        content.push_str(&format!("\n\n**Options**\n{}", summary.join("\n")));
    }
    if let Some(note) = note {
        content.push_str(&format!("\n\n{note}"));
    }
    let classic_toggle = button(
        if on { SUCCESS } else { SECONDARY },
        info.name,
        if on { "✅" } else { "⬜" },
        &format!("cinder:modtoggle:{}:0", m.id()),
    );
    View {
        content: content.chars().take(1900).collect(),
        components: vec![row(vec![classic_toggle]), row(vec![back, all])],
        embeds: Vec::new(),
        rich: vec![rich_ui::container(parts)],
    }
}

/// The window to change a text, a number or a list.
fn option_window(m: Mod, i: usize, o: &OptionInfo, cfg: &crate::config::Config) -> Reply {
    let value = settings::get_option(cfg, o.path).unwrap_or(Value::Null);
    let secret = is_secret(o.path);
    let (style, prefill, hint) = match o.kind {
        OptKind::Number { min, max } => (1, value.to_string(), format!("A number from {min} to {max}")),
        OptKind::Lines { placeholder } => {
            let lines: Vec<&str> = value.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            (2, lines.join("\n"), placeholder.to_string())
        }
        OptKind::Text { .. } if secret => (1, String::new(), "Leave empty to keep the current one".to_string()),
        OptKind::Text { placeholder } => (1, value.as_str().unwrap_or_default().to_string(), placeholder.to_string()),
        _ => return Reply::Message(View::text("This option is changed with its button.")),
    };
    if prefill.chars().count() > 4000 {
        return Reply::Message(View::text(
            "This list is too long to edit in Discord: use **All options** (settings page).",
        ));
    }
    let short = |s: &str, max: usize| -> String {
        if s.chars().count() <= max {
            s.to_string()
        } else {
            format!("{}…", s.chars().take(max - 1).collect::<String>())
        }
    };
    let mut input = json!({
        "type": 4,
        "custom_id": "value",
        "label": short(o.label, 45),
        "style": style,
        "required": false,
        "max_length": 4000,
        "value": prefill,
    });
    if !hint.is_empty() {
        input["placeholder"] = json!(short(&hint, 100));
    }
    Reply::Modal {
        custom_id: format!("cinder:optset:{}:{i}", m.id()),
        title: short(m.name(), 45),
        components: vec![row(vec![input])],
    }
}

/// A window of [`option_window`] was sent: the new value, or why not.
fn option_from_window(o: &OptionInfo, text: &str) -> Result<Option<Value>, String> {
    match o.kind {
        OptKind::Number { min, max } => match text.trim().parse::<i64>() {
            Ok(n) if (min..=max).contains(&n) => Ok(Some(json!(n))),
            _ => Err(format!("⚠️ **{}**: pick a number from {min} to {max}.", o.label)),
        },
        OptKind::Lines { .. } => {
            Ok(Some(json!(text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>())))
        }
        OptKind::Text { .. } if is_secret(o.path) && text.trim().is_empty() => Ok(None),
        OptKind::Text { .. } => Ok(Some(json!(text.trim()))),
        _ => Ok(None),
    }
}

/// Where "only here" applies: the server, or with `chat` this chat only.
/// Returns its id, its name and what it is.
fn place_for(app: &App, guild: Option<u64>, channel: u64, chat: bool) -> (u64, String, &'static str) {
    match guild {
        Some(guild) if !chat => {
            (guild, crate::plugins::guilds::guild_name(app, guild).unwrap_or_else(|| "this server".into()), "server")
        }
        _ => {
            let name = crate::plugins::guilds::describe_channel(app, channel)
                .map(|(c, _)| format!("#{c}"))
                .unwrap_or_else(|| "this chat".into());
            (channel, name, "chat")
        }
    }
}

/// The mods listed by [`here_view`]: those that act on chats and are on, or
/// turned off in this place.
fn here_mods(cfg: &crate::config::Config, place: u64) -> Vec<Mod> {
    let off = scopes::off_in(cfg, place);
    scopes::SCOPABLE
        .iter()
        .filter_map(|id| Mod::find(id))
        .filter(|m| m.is_on(cfg) || off.iter().any(|o| o == m.id()))
        .collect()
}

/// The mods that act on chats, with a button each to turn them off in this
/// server (or chat) only.
fn here_view(app: &App, guild: Option<u64>, channel: u64, chat: bool, page: usize) -> View {
    let cfg = app.cfg();
    let (place, name, kind) = place_for(app, guild, channel, chat);
    let off = scopes::off_in(&cfg, place);
    let mods = here_mods(&cfg, place);
    let mut content = format!("📍 **Mods in {name}** · click a mod to turn it off here only\n");
    if mods.is_empty() {
        content.push_str("None of the mods that act on chats is on.");
    }
    for m in &mods {
        let here = !off.iter().any(|o| o == m.id());
        content.push_str(&if here {
            format!("✅ **{}**\n", m.name())
        } else {
            format!("⛔ **{}** · off here\n", m.name())
        });
    }
    let mut components: Vec<Value> = mods
        .chunks(5)
        .take(4)
        .map(|chunk| {
            row(chunk
                .iter()
                .map(|m| {
                    let here = !off.iter().any(|o| o == m.id());
                    button(
                        if here { SUCCESS } else { SECONDARY },
                        m.name(),
                        if here { "✅" } else { "⛔" },
                        &format!("cinder:here-toggle:{kind}:{}", m.id()),
                    )
                })
                .collect())
        })
        .collect();
    let mut nav = vec![button(SECONDARY, "Back", "◀️", "cinder:home")];
    if guild.is_some() {
        nav.push(if chat {
            button(SECONDARY, "Whole server", "🏠", "cinder:here:server")
        } else {
            button(SECONDARY, "This channel only", "#️⃣", "cinder:here:chat")
        });
    }

    // Rich: a section per mod, its button saying whether it works here.
    let (count, page) = pages(mods.len(), page);
    let mut parts = vec![rich_ui::text(format!(
        "### 📍 Mods in {name}\n-# Turn a mod off in this {kind} only: everywhere else it stays as it is{}",
        page_line(page, count)
    ))];
    parts.push(rich_ui::separator(false));
    if mods.is_empty() {
        parts.push(rich_ui::text("None of the mods that act on chats is on."));
    }
    for m in mods.iter().skip(page * PAGE).take(PAGE) {
        let here = !off.iter().any(|o| o == m.id());
        let (style, label) = if here { (SUCCESS, "On here") } else { (SECONDARY, "Off here") };
        parts.push(rich_ui::section(
            format!("**{}**\n-# {}", m.name(), m.label()),
            button(style, label, "", &format!("cinder:here-toggle:{kind}:{}", m.id())),
        ));
    }
    parts.push(rich_ui::separator(false));
    let mut rich_nav = nav.clone();
    rich_nav.extend(page_buttons(page, count, |p| format!("cinder:here-page:{kind}:{p}")));
    parts.push(row(rich_nav));

    components.push(row(nav));
    View {
        content: content.trim_end().to_string(),
        components,
        embeds: Vec::new(),
        rich: vec![rich_ui::container(parts)],
    }
}

async fn read_all_text(app: &App) -> String {
    match actions::read_all(app).await {
        Ok(0) => "✅ Everything was already read.".to_string(),
        Ok(n) => format!("✅ **{n}** channel(s) marked as read."),
        Err(e) => format!("Could not mark everything as read: {e:#}"),
    }
}

fn tags_text(app: &App) -> String {
    let cfg = app.cfg();
    let tags = crate::plugins::outgoing::tag_list(&cfg);
    if tags.is_empty() {
        return "🏷️ No tags yet. Add some on the settings page (Sending messages → Tags), as `name: text`.".to_string();
    }
    let mut text = String::from("🏷️ **Your tags** (type `;;name` in a message):\n");
    for (name, value) in tags {
        let preview = crate::util::one_line(&value, 60);
        text.push_str(&format!("`;;{name}` {preview}\n"));
    }
    if !cfg.mods.tags {
        text.push_str("-# The Tags mod is off: turn it on in /cinder menu.");
    }
    text
}

/// Sends the link of the Spotify track you listen to in the chat.
async fn share_spotify(app: &App, channel_id: Option<u64>) -> String {
    let track = {
        let s = app.session.lock().unwrap();
        s.own_activities.iter().find(|a| a["type"] == 2 && a["name"] == "Spotify").and_then(|a| {
            a["sync_id"].as_str().map(|id| (id.to_string(), a["details"].as_str().unwrap_or("").to_string()))
        })
    };
    let (Some((id, title)), Some(channel)) = (track, channel_id) else {
        return "🎵 Discord does not show you listening to Spotify right now (connect Spotify in Discord's settings)."
            .to_string();
    };
    let link = format!("https://open.spotify.com/track/{id}");
    match crate::discord_api::call(
        app,
        http::Method::POST,
        &format!("/channels/{channel}/messages"),
        Some(&json!({ "content": link })),
    )
    .await
    {
        Ok(_) => format!("🎵 Shared **{title}**."),
        Err(e) => format!("Could not share the track: {e:#}"),
    }
}

fn help_view() -> View {
    View {
        content: format!("{}\n-# Everything is also in the panel: `/cinder menu`.", commands::HELP),
        embeds: Vec::new(),
        rich: Vec::new(),
        components: vec![row(vec![button(SECONDARY, "Back", "◀️", "cinder:home")])],
    }
}

async fn respond(app: &Arc<App>, payload: &Value) -> Reply {
    let data = &payload["data"];
    let channel_id = snowflake(&payload["channel_id"]);
    match payload["type"].as_u64().unwrap_or_default() {
        APPLICATION_COMMAND => match data["type"].as_u64().unwrap_or(CHAT_INPUT) {
            CHAT_INPUT => {
                let sub = &data["options"][0];
                let option = |name: &str| {
                    sub["options"].as_array().and_then(|o| o.iter().find(|x| x["name"] == name)).map(|x| &x["value"])
                };
                match sub["name"].as_str().unwrap_or("menu") {
                    "clear" => {
                        let everywhere = option("where").and_then(Value::as_str) == Some("everywhere");
                        let scope = if everywhere { None } else { channel_id };
                        Reply::Message(View::text(match commands::forget_all(app, scope) {
                            Ok(n) if everywhere => format!("🧹 cinder forgot {n} deleted or edited message(s) everywhere."),
                            Ok(n) => format!("🧹 cinder forgot {n} deleted or edited message(s) in this chat."),
                            Err(e) => format!("Could not clear the history: {e:#}"),
                        }))
                    }
                    "settings" => {
                        settings::web::open_page(app);
                        Reply::Message(View::text("⚙️ cinder's settings are open in your browser."))
                    }
                    "help" => Reply::Message(help_view()),
                    "reminders" => Reply::Message(reminders_view(app, None)),
                    "tags" => Reply::Message(View::text(tags_text(app))),
                    "readall" => Reply::Message(View::text(read_all_text(app).await)),
                    "snipe" => Reply::Message(View::text(actions::snipe(app, channel_id.unwrap_or_default()))),
                    "server" => Reply::Message(match snowflake(&payload["guild_id"]) {
                        Some(guild) => match actions::server_info(app, guild).await {
                            Ok(embed) => View { rich: rich_ui::from_embed(&embed), embeds: vec![embed], ..Default::default() },
                            Err(e) => View::text(format!("Could not load this server: {e:#}")),
                        },
                        None => View::text("This is not a server."),
                    }),
                    "top" => Reply::Message(View::text(
                        match actions::first_message(app, snowflake(&payload["guild_id"]), channel_id.unwrap_or_default()).await {
                            Ok(text) => text,
                            Err(e) => format!("Could not find the first message: {e:#}"),
                        },
                    )),
                    "invite" => Reply::Message(View::text(match crate::discord_api::call(app, http::Method::POST, "/users/@me/invites", Some(&json!({}))).await {
                        Ok(invite) => match invite["code"].as_str() {
                            Some(code) => format!("🤝 Your friend invite: https://discord.gg/{code}\n-# Anyone with this link can add you as a friend. It expires in a week."),
                            None => "Discord did not give an invite code.".to_string(),
                        },
                        Err(e) => format!("Could not create the invite: {e:#}"),
                    })),
                    "spotify" => Reply::Message(View::text(share_spotify(app, channel_id).await)),
                    "activity" => {
                        let text = |name: &str| option(name).and_then(Value::as_str).unwrap_or_default().trim().to_string();
                        let (name, kind, details, state) = (text("name"), text("kind"), text("details"), text("state"));
                        settings::update(app, |c| {
                            c.mods.custom_rpc = !name.is_empty();
                            if !name.is_empty() {
                                c.rpc.name = name.clone();
                                c.rpc.details = details.clone();
                                c.rpc.state = state.clone();
                                if !kind.is_empty() {
                                    c.rpc.kind = kind.clone();
                                }
                            }
                        });
                        Reply::Message(View::text(if name.is_empty() {
                            "🎮 Your custom activity is off.".to_string()
                        } else {
                            format!("🎮 Others now see you **{}**. `/cinder activity` without a name stops it.", name)
                        }))
                    }
                    _ => Reply::Message(home(app, None)),
                }
            }
            // Right-click a message or a user: told apart by their names, so
            // that a command can't end up under the other kind.
            MESSAGE_COMMAND | USER_COMMAND => {
                let target = snowflake(&data["target_id"]).unwrap_or_default();
                match data["name"].as_str().unwrap_or_default() {
                    FORGET_MESSAGE => Reply::Message(View::text(match commands::forget_message(app, target) {
                        Ok(true) => "🗑️ Forgotten: this message now shows as Discord has it.",
                        Ok(false) => "This message has no deleted or edited history kept by cinder.",
                        Err(_) => "Could not forget this message.",
                    })),
                    TRANSLATE => {
                        let message = &data["resolved"]["messages"][target.to_string()];
                        let cfg = app.cfg();
                        let text = message["content"].as_str().unwrap_or_default();
                        Reply::Message(View::text(if !cfg.mods.translate {
                            "Translate is off: turn it on in /cinder menu (Extras).".to_string()
                        } else {
                            actions::translate(text, &cfg.translate.target)
                                .await
                                .inspect(|_| app.health.acted("translate"))
                                .unwrap_or_else(|e| format!("Could not translate: {e:#}"))
                        }))
                    }
                    VIEW_RAW => {
                        Reply::Message(View::text(actions::raw(&data["resolved"]["messages"][target.to_string()])))
                    }
                    SHOW_PREVIEWS => {
                        let message = data["resolved"]["messages"][target.to_string()].clone();
                        let channel = channel_id.unwrap_or_default();
                        Reply::Message(View::text(
                            actions::unsuppress(app, channel, &message)
                                .await
                                .unwrap_or_else(|e| format!("Could not show the previews: {e:#}")),
                        ))
                    }
                    WRITE_REVIEW => {
                        let user = &data["resolved"]["users"][target.to_string()];
                        let name = user["global_name"].as_str().or_else(|| user["username"].as_str()).unwrap_or("them");
                        if crate::plugins::external::reviewdb_token(app).is_none() {
                            Reply::Message(View {
                                content: "⭐ To write reviews, cinder connects to ReviewDB with your Discord account, like \
                                          Vencord does: Discord lets ReviewDB's app know who you are (nothing else), and \
                                          ReviewDB gives cinder a key, kept on this computer."
                                    .into(),
                                components: vec![row(vec![button(PRIMARY, "Connect ReviewDB", "⭐", "cinder:reviewdb-connect")])],
                                embeds: Vec::new(),
                                rich: Vec::new(),
                            })
                        } else {
                            Reply::Modal {
                                custom_id: format!("cinder:review:{target}"),
                                title: crate::util::one_line(&format!("Review of {name}"), 40),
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
                    }
                    ONLINE_ALERTS => {
                        let user = &data["resolved"]["users"][target.to_string()];
                        let name = user["global_name"].as_str().or_else(|| user["username"].as_str()).unwrap_or("them");
                        let watching = crate::plugins::online::toggle(app, target, name);
                        Reply::Message(online_view(target, name, watching))
                    }
                    REMIND_ME => {
                        let message = &data["resolved"]["messages"][target.to_string()];
                        let draft = Draft::of(message, channel_id.unwrap_or_default(), snowflake(&payload["guild_id"]));
                        app.reminders.draft(target, draft);
                        Reply::Message(remind_view(target))
                    }
                    PERMISSIONS => {
                        let guild = snowflake(&payload["guild_id"]);
                        let member = &data["resolved"]["members"][target.to_string()];
                        let roles: Vec<u64> = match member["roles"].as_array() {
                            Some(list) => list.iter().filter_map(snowflake).collect(),
                            None if Some(target) == app.self_id() => {
                                guild.map(|g| actions::my_roles(app, g)).unwrap_or_default()
                            }
                            None => Vec::new(),
                        };
                        Reply::Message(View::text(actions::permissions(app, guild, target, &roles).await))
                    }
                    SET_NICKNAME => {
                        let user = &data["resolved"]["users"][target.to_string()];
                        let name = user["global_name"].as_str().or_else(|| user["username"].as_str()).unwrap_or("them");
                        let current = crate::plugins::presence::local_nickname(&app.cfg(), target).unwrap_or_default();
                        Reply::Modal {
                            custom_id: format!("cinder:nick:{target}"),
                            title: crate::util::one_line(&format!("My nickname for {name}"), 40),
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
                    other => Reply::Message(View::text(format!("Unknown action: {other}"))),
                }
            }
            _ => Reply::Message(home(app, None)),
        },
        MESSAGE_COMPONENT => component(app, payload, channel_id),
        MODAL_SUBMIT if data["custom_id"].as_str().is_some_and(|c| c.starts_with("cinder:optset:")) => {
            option_submitted(app, payload)
        }
        MODAL_SUBMIT => match data["custom_id"].as_str().and_then(|c| c.strip_prefix("cinder:review:")) {
            Some(user) => {
                let user = user.parse().unwrap_or_default();
                let comment = modal_value(data, "comment");
                Reply::Message(View::text(match crate::plugins::external::add_review(app, user, &comment).await {
                    Ok(answer) => format!("⭐ {answer}"),
                    Err(e) => format!("Could not post the review: {e:#}"),
                }))
            }
            None => modal_submit(app, data),
        },
        _ => Reply::Message(home(app, None)),
    }
}

/// The window of an option was sent: the option changes, and the mod's
/// panel shows it (in place when Phoenix says which message it came from).
fn option_submitted(app: &Arc<App>, payload: &Value) -> Reply {
    let data = &payload["data"];
    let mut parts = data["custom_id"].as_str().unwrap_or_default().split(':').skip(2);
    let Some(m) = parts.next().and_then(Mod::find) else {
        return Reply::Message(View::text("This mod no longer exists."));
    };
    let Some((i, o)) = parts.next().and_then(|i| option_of(m, i)) else {
        return Reply::Message(mod_view(app, m, 0, None));
    };
    let note = match option_from_window(o, &modal_value(data, "value")) {
        Ok(Some(value)) => {
            if settings::set_option(app, o.path, value) {
                info!("{} changed (Discord panel)", o.path);
                format!("✅ **{}** saved.", o.label)
            } else {
                format!("⚠️ **{}** could not be saved.", o.label)
            }
        }
        Ok(None) => format!("**{}** is unchanged.", o.label),
        Err(why) => why,
    };
    let view = mod_view(app, m, page_of(i), Some(&note));
    if snowflake(&payload["message_id"]).is_some() {
        Reply::Update(view)
    } else {
        Reply::Message(view)
    }
}

/// The text typed in a field of a submitted window.
fn modal_value(data: &Value, field: &str) -> String {
    data["components"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|r| r["components"].as_array().into_iter().flatten())
        .find(|c| c["custom_id"] == field)
        .and_then(|c| c["value"].as_str())
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// A window was filled in.
fn modal_submit(app: &Arc<App>, data: &Value) -> Reply {
    let custom_id = data["custom_id"].as_str().unwrap_or_default();
    let value = |field: &str| modal_value(data, field);
    if let Some(message) = custom_id.strip_prefix("cinder:remind-at:").and_then(|m| m.parse::<u64>().ok()) {
        let text = value("when");
        return Reply::Message(match reminders::parse_when(&text, crate::journal::local_now()) {
            None => View::text(format!(
                "⏰ cinder did not understand “{}”. Examples: `45m`, `2h`, `1h30m`, `18:30`, `tomorrow 9:00`, `2026-12-24 10:00`.",
                crate::util::one_line(&text, 40)
            )),
            Some(due) => match app.reminders.add(message, due.unix_timestamp()) {
                Some(r) => reminder_set_view(&r),
                None => View::text(NO_LONGER_KNOWN),
            },
        });
    }
    if let Some(user) = custom_id.strip_prefix("cinder:nick:").and_then(|u| u.parse::<u64>().ok()) {
        let nickname = value("nickname").replace(':', " ");
        settings::update(app, |c| {
            c.local_names
                .names
                .retain(|line| line.split_once(':').and_then(|(id, _)| id.trim().parse::<u64>().ok()) != Some(user));
            if !nickname.is_empty() {
                c.local_names.names.push(format!("{user}: {nickname}"));
                c.mods.local_nicknames = true;
            }
        });
        return Reply::Message(View::text(if nickname.is_empty() {
            "✅ Your nickname for them is removed.".to_string()
        } else {
            format!("✅ You now see them as **{nickname}**. Only you see it.")
        }));
    }
    Reply::Message(View::text("Saved."))
}

/// A time as shown in menus: `2026-12-24 10:00`, local time.
fn local_time(unix: i64) -> String {
    let offset = crate::journal::local_now().offset();
    match time::OffsetDateTime::from_unix_timestamp(unix) {
        Ok(t) => {
            let t = t.to_offset(offset);
            format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year(), u8::from(t.month()), t.day(), t.hour(), t.minute())
        }
        Err(_) => String::new(),
    }
}

/// A reminder as the text of a link (no brackets to break it).
fn reminder_link(r: &Reminder, width: usize) -> String {
    format!("[{}]({})", r.summary(width).replace(['[', ']'], ""), r.link())
}

/// After turning online alerts on or off for someone.
fn online_view(id: u64, name: &str, watching: bool) -> View {
    let (content, label, emoji) = if watching {
        (
            format!("🟢 cinder will tell you when **{name}** comes online (a notification on your computer).\n-# Someone back within 5 minutes is not announced again. Everyone you chose: settings page → Online alerts."),
            "Stop",
            "🔕",
        )
    } else {
        (format!("🔕 No more alerts when **{name}** comes online."), "Undo", "🟢")
    };
    let toggle = button(SECONDARY, label, emoji, &format!("cinder:online-toggle:{id}"));
    View {
        rich: vec![rich_ui::container(vec![rich_ui::section(content.clone(), toggle.clone())])],
        content,
        embeds: Vec::new(),
        components: vec![row(vec![toggle])],
    }
}

/// When to be reminded of a message.
fn remind_view(message_id: u64) -> View {
    let (evening, evening_id) = reminders::evening_choice(crate::journal::local_now());
    let choice = |label: &str, id: &str| button(SECONDARY, label, "", &format!("cinder:remind:{message_id}:{id}"));
    View {
        content: "⏰ **Remind me about this message** · when? Only you will see the reminder.".into(),
        embeds: Vec::new(),
        rich: Vec::new(),
        components: vec![row(vec![
            choice("In 1 hour", "1h"),
            choice("In 3 hours", "3h"),
            choice(evening, evening_id),
            choice("Tomorrow (9:00)", "tomorrow"),
            button(PRIMARY, "Other…", "✏️", &format!("cinder:remind-other:{message_id}")),
        ])],
    }
}

fn reminder_set_view(r: &Reminder) -> View {
    View {
        content: format!("⏰ Reminder set for <t:{0}:F> (<t:{0}:R>): {1}", r.due, reminder_link(r, 80)),
        embeds: Vec::new(),
        rich: Vec::new(),
        components: vec![row(vec![
            button(SECONDARY, "Cancel it", "🗑️", &format!("cinder:remind-cancel:{}", r.id)),
            button(SECONDARY, "All reminders", "⏰", "cinder:reminders"),
        ])],
    }
}

const NO_LONGER_KNOWN: &str =
    "cinder no longer knows this message (it was restarted): right-click it again → Apps → cinder → Remind me.";

/// Your reminders, with a menu to cancel one.
fn reminders_view(app: &App, note: Option<&str>) -> View {
    let list = app.reminders.upcoming();
    let mut content = String::from("⏰ **Your reminders**\n");
    if list.is_empty() {
        content.push_str("None yet. Right-click a message → Apps → cinder → **Remind me**.\n");
    }
    for r in list.iter().take(10) {
        content.push_str(&format!("• <t:{}:R> · {}\n", r.due, reminder_link(r, 80)));
    }
    if list.len() > 10 {
        content.push_str(&format!("…and {} more (settings page).\n", list.len() - 10));
    }
    if let Some(note) = note {
        content.push_str(&format!("\n{note}"));
    }
    let mut components = Vec::new();
    if !list.is_empty() {
        let options: Vec<Value> = list
            .iter()
            .take(25)
            .map(|r| {
                json!({
                    "label": r.summary(95),
                    "value": r.id.to_string(),
                    "description": local_time(r.due),
                    "emoji": { "name": "🗑️" },
                })
            })
            .collect();
        components.push(row(vec![json!({
            "type": 3,
            "custom_id": "cinder:remind-cancel-pick",
            "placeholder": "Cancel a reminder…",
            "options": options,
            "min_values": 1,
            "max_values": 1,
        })]));
    }
    components.push(row(vec![button(SECONDARY, "Back", "◀️", "cinder:home")]));

    // Rich: a section per reminder, with its own button to cancel it.
    let mut parts = vec![rich_ui::text("### ⏰ Your reminders\n-# Only you see them, in the chat you are in")];
    if let Some(note) = note {
        parts.push(rich_ui::text(note));
    }
    parts.push(rich_ui::separator(false));
    if list.is_empty() {
        parts.push(rich_ui::text("None yet. Right-click a message → Apps → cinder → **Remind me**."));
    }
    for r in list.iter().take(PAGE) {
        parts.push(rich_ui::section(
            format!("<t:{}:R> · {}", r.due, reminder_link(r, 80)),
            button(SECONDARY, "Cancel", "🗑️", &format!("cinder:remind-cancel-list:{}", r.id)),
        ));
    }
    if list.len() > PAGE {
        parts.push(rich_ui::text(format!("-# …and {} more (settings page).", list.len() - PAGE)));
    }
    parts.push(rich_ui::separator(false));
    parts.push(row(vec![button(SECONDARY, "Back", "◀️", "cinder:home")]));
    View {
        content: content.trim_end().to_string(),
        components,
        embeds: Vec::new(),
        rich: vec![rich_ui::container(parts)],
    }
}

/// A reminder whose time came, in the chat you were last in (or the
/// message's), with buttons to be reminded again.
pub fn show_reminder(app: &App, r: &Reminder) {
    let channel = app.reminders.last_channel().unwrap_or(r.channel_id);
    // "In 1 hour" again needs to know the message.
    app.reminders.draft(
        r.message_id,
        Draft { channel_id: r.channel_id, guild_id: r.guild_id, author: r.author.clone(), snippet: r.snippet.clone() },
    );
    let guild = crate::plugins::guilds::guild_id(app, channel).map(|g| g.to_string());
    let payload = json!({ "data": { "name": "cinder", "type": CHAT_INPUT }, "guild_id": guild });
    let view = View {
        content: format!("⏰ **Reminder** · {}\n-# Set for <t:{}:f>", reminder_link(r, 150), r.due),
        embeds: Vec::new(),
        rich: Vec::new(),
        components: vec![row(vec![
            button(SECONDARY, "In 1 hour", "", &format!("cinder:remind:{}:1h", r.message_id)),
            button(SECONDARY, "Tomorrow (9:00)", "", &format!("cinder:remind:{}:tomorrow", r.message_id)),
            button(SUCCESS, "Done", "✅", "cinder:remind-done"),
        ])],
    };
    let msg = message(app, &payload, &next_snowflake().to_string(), channel, next_snowflake(), &view);
    app.inject("MESSAGE_CREATE", msg);
    info!("reminder shown");
}

/// Written once a version said hello (see [`welcome_once`]).
const WELCOMED_FILE: &str = "welcomed-version.txt";
static WELCOMED: AtomicBool = AtomicBool::new(false);

/// What's new in this version: the first lines of its CHANGELOG entry
/// ("Unreleased" for a build made between two releases).
fn whats_new() -> Vec<String> {
    const CHANGELOG: &str = include_str!("../../CHANGELOG.md");
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]*\)").unwrap());
    let heading = format!("[{}]", env!("CARGO_PKG_VERSION"));
    let sections: Vec<&str> = CHANGELOG.split("\n## ").collect();
    let section = sections
        .iter()
        .find(|s| s.starts_with(&heading))
        .or_else(|| sections.iter().find(|s| s.starts_with("[Unreleased]")))
        .copied()
        .unwrap_or_default();
    section
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .map(|line| headline(&LINK.replace_all(line, "$1"), 260))
        .take(6)
        .collect()
}

/// The first sentence of a changelog entry, at most `max` characters: cut
/// at a word, never inside `code` or **bold**.
fn headline(line: &str, max: usize) -> String {
    let line = line.trim();
    let first = line.find(". ").map(|i| &line[..=i]).unwrap_or(line);
    if first.chars().count() <= max {
        return first.to_string();
    }
    let mut cut: String = first.chars().take(max).collect();
    if let Some(space) = cut.rfind(' ') {
        cut.truncate(space);
    }
    // An opened `code` or **bold** would swallow the rest of the panel.
    for mark in ["`", "**"] {
        if cut.matches(mark).count() % 2 == 1 {
            if let Some(open) = cut.rfind(mark) {
                cut.truncate(open);
            }
        }
    }
    format!("{}…", cut.trim_end_matches([' ', ',', ':', ';', '(']))
}

fn welcome_view() -> View {
    let version = env!("CARGO_PKG_VERSION");
    let news = whats_new();
    let mut content = format!("🔥 **cinder {version}** is running. Only you see this message.\n");
    if !news.is_empty() {
        content.push_str("\n**What's new**\n");
        for line in &news {
            content.push_str(&format!("• {line}\n"));
        }
    }
    const HOW: &str = "Every mod is in the panel, sorted by category: the button below, or `/cinder menu` in any chat.";
    content.push_str(&format!("\n{HOW}"));
    let buttons = row(vec![
        button(PRIMARY, "Open the panel", "🔥", "cinder:home"),
        button(SECONDARY, "All options", "⚙️", "cinder:settings"),
        json!({
            "type": 2,
            "style": LINK_BUTTON,
            "label": "What's new",
            "url": format!("https://github.com/serdeza01/cinder/releases/tag/v{version}"),
        }),
        button(SECONDARY, "Don't show again", "🔕", "cinder:no-welcome"),
    ]);

    // Rich: a title with the ember, what's new, then the buttons.
    let mut parts = vec![rich_ui::section(
        format!("### cinder {version} is running\n-# Only you see this message"),
        rich_ui::cinder_icon(),
    )];
    if !news.is_empty() {
        let list: Vec<String> = news.iter().map(|line| format!("• {line}")).collect();
        parts.push(rich_ui::separator(false));
        parts.push(rich_ui::text(format!("**What's new**\n{}", list.join("\n"))));
    }
    parts.push(rich_ui::separator(false));
    parts.push(rich_ui::text(HOW));
    parts.push(buttons.clone());
    View { content, embeds: Vec::new(), components: vec![buttons], rich: vec![rich_ui::container(parts)] }
}

/// After installing or updating cinder, the first chat you open gets a short
/// message from cinder's app: what's new and how to open the panel. Once per
/// version, and only you see it.
pub fn welcome_once(app: &Arc<App>, channel_id: u64) {
    if !app.cfg().general.welcome_messages || app.safe.is_active() || WELCOMED.swap(true, Ordering::Relaxed) {
        return;
    }
    let marker = app.paths.root.join(WELCOMED_FILE);
    if std::fs::read_to_string(&marker).is_ok_and(|v| v.trim() == env!("CARGO_PKG_VERSION")) {
        return;
    }
    if app.injector.lock().unwrap().is_none() {
        // Not connected to the gateway yet: the next chat will do.
        WELCOMED.store(false, Ordering::Relaxed);
        return;
    }
    let _ = std::fs::write(&marker, env!("CARGO_PKG_VERSION"));
    let app = app.clone();
    tokio::spawn(async move {
        // After the chat's messages, so that it shows at the bottom.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let guild = crate::plugins::guilds::guild_id(&app, channel_id).map(|g| g.to_string());
        let payload = json!({ "data": { "name": "cinder", "type": CHAT_INPUT }, "guild_id": guild });
        let interaction = next_snowflake().to_string();
        let msg = message(&app, &payload, &interaction, channel_id, next_snowflake(), &welcome_view());
        app.inject("MESSAGE_CREATE", msg);
        info!("welcome message shown");
    });
}

/// A button or a menu of the panel was used.
fn component(app: &Arc<App>, payload: &Value, channel_id: Option<u64>) -> Reply {
    let data = &payload["data"];
    let custom_id = data["custom_id"].as_str().unwrap_or_default();
    let mut parts = custom_id.split(':');
    if parts.next() != Some("cinder") {
        return Reply::Update(home(app, None));
    }
    match (parts.next().unwrap_or_default(), parts.next()) {
        // The menu of the classic panel, or a category's button in the rich one.
        ("category", _) | ("cat", _) => {
            let id = data["values"][0].as_str().or(custom_id.strip_prefix("cinder:cat:")).unwrap_or_default();
            match Category::find(id) {
                Some(c) => Reply::Update(category_view(app, c, 0, None)),
                None => Reply::Update(home(app, None)),
            }
        }
        ("page", Some(id)) => {
            let page = parts.next().and_then(|p| p.parse().ok()).unwrap_or_default();
            match Category::find(id) {
                Some(c) => Reply::Update(category_view(app, c, page, None)),
                None => Reply::Update(home(app, None)),
            }
        }
        ("toggle", Some(id)) => match Mod::find(id) {
            Some(m) => {
                let on = !m.is_on(&app.cfg());
                settings::set_mod(app, m, on);
                info!("{} {} (Discord panel)", m.id(), if on { "on" } else { "off" });
                let category = m.info().category;
                let index = Mod::in_category(category).position(|x| x == m).unwrap_or_default();
                Reply::Update(category_view(app, category, page_of(index), None))
            }
            None => Reply::Update(home(app, Some("This mod no longer exists."))),
        },
        ("options-of", _) | ("mod", _) => {
            let id = data["values"][0].as_str().or(custom_id.strip_prefix("cinder:mod:")).unwrap_or_default();
            match Mod::find(id) {
                Some(m) => Reply::Update(mod_view(app, m, 0, None)),
                None => Reply::Update(home(app, Some("This mod no longer exists."))),
            }
        }
        ("modpage", Some(id)) => {
            let page = parts.next().and_then(|p| p.parse().ok()).unwrap_or_default();
            match Mod::find(id) {
                Some(m) => Reply::Update(mod_view(app, m, page, None)),
                None => Reply::Update(home(app, None)),
            }
        }
        ("modtoggle", Some(id)) => match Mod::find(id) {
            Some(m) => {
                let page = parts.next().and_then(|p| p.parse().ok()).unwrap_or_default();
                let on = !m.is_on(&app.cfg());
                settings::set_mod(app, m, on);
                info!("{} {} (Discord panel)", m.id(), if on { "on" } else { "off" });
                Reply::Update(mod_view(app, m, page, None))
            }
            None => Reply::Update(home(app, Some("This mod no longer exists."))),
        },
        (kind @ ("opt" | "optsel" | "optedit"), Some(id)) => {
            let Some(m) = Mod::find(id) else { return Reply::Update(home(app, None)) };
            let Some((i, o)) = parts.next().and_then(|i| option_of(m, i)) else {
                return Reply::Update(mod_view(app, m, 0, None));
            };
            let cfg = app.cfg();
            let note = match (kind, o.kind) {
                ("opt", OptKind::Bool) => {
                    let on = settings::get_option(&cfg, o.path).and_then(|v| v.as_bool()).unwrap_or_default();
                    settings::set_option(app, o.path, json!(!on));
                    None
                }
                ("optsel", OptKind::Select { choices }) => {
                    let picked = data["values"][0].as_str().unwrap_or_default();
                    match choices.iter().find(|(v, _)| *v == picked) {
                        Some((v, _)) => {
                            settings::set_option(app, o.path, json!(v));
                            None
                        }
                        None => Some("⚠️ Unknown choice."),
                    }
                }
                ("optedit", _) => return option_window(m, i, o, &cfg),
                _ => None,
            };
            info!("{} changed (Discord panel)", o.path);
            Reply::Update(mod_view(app, m, page_of(i), note))
        }
        ("settings", _) => {
            settings::web::open_page(app);
            Reply::Update(home(app, Some("⚙️ Every option is open in your browser.")))
        }
        ("clear-here", _) => {
            let note = match commands::forget_all(app, channel_id) {
                Ok(n) => format!("🧹 cinder forgot {n} deleted or edited message(s) in this chat."),
                Err(e) => format!("Could not clear the history: {e:#}"),
            };
            Reply::Update(home(app, Some(&note)))
        }
        ("update", _) => {
            update::start_from_menu(app, &tokio::runtime::Handle::current());
            Reply::Update(home(
                app,
                Some("⬆️ Installing the new version… Discord reconnects by itself in a few seconds."),
            ))
        }
        ("no-welcome", _) => {
            settings::update(app, |c| c.general.welcome_messages = false);
            Reply::Update(View::text(
                "🔕 cinder will not show this message after updates anymore. To see it again: settings page → Discord.",
            ))
        }
        ("here", kind) => {
            let guild = snowflake(&payload["guild_id"]);
            Reply::Update(here_view(app, guild, channel_id.unwrap_or_default(), kind == Some("chat"), 0))
        }
        ("here-page", Some(kind)) => {
            let page = parts.next().and_then(|p| p.parse().ok()).unwrap_or_default();
            let guild = snowflake(&payload["guild_id"]);
            Reply::Update(here_view(app, guild, channel_id.unwrap_or_default(), kind == "chat", page))
        }
        ("here-toggle", Some(kind)) => {
            let id = parts.next().unwrap_or_default();
            let guild = snowflake(&payload["guild_id"]);
            let channel = channel_id.unwrap_or_default();
            let chat = kind == "chat";
            let (place, name, _) = place_for(app, guild, channel, chat);
            if scopes::SCOPABLE.contains(&id) {
                let off = scopes::off_in(&app.cfg(), place).iter().any(|o| o == id);
                scopes::set(app, place, &name, id, !off);
                info!("{id} {} in one {kind} (Discord panel)", if off { "back on" } else { "off" });
            }
            let index = here_mods(&app.cfg(), place).iter().position(|m| m.id() == id).unwrap_or_default();
            Reply::Update(here_view(app, guild, channel, chat, page_of(index)))
        }
        ("reviewdb-connect", _) => {
            let app2 = app.clone();
            tokio::spawn(async move {
                match crate::plugins::external::connect_reviewdb(&app2).await {
                    Ok(()) => app2.notify(
                        "cinder is connected to ReviewDB",
                        "Right-click someone again → Apps → cinder → Write a ReviewDB review.",
                    ),
                    Err(e) => app2.notify("cinder could not connect to ReviewDB", &format!("{e:#}")),
                }
            });
            Reply::Update(View::text(
                "⭐ Connecting to ReviewDB… A notification tells you when it is done. Then right-click the person \
                 again → Apps → cinder → Write a ReviewDB review.",
            ))
        }
        ("remind", Some(message)) => {
            let message: u64 = message.parse().unwrap_or_default();
            let choice = parts.next().unwrap_or_default();
            let Some(due) = reminders::preset(choice, crate::journal::local_now()) else {
                return Reply::Update(View::text("⏰ That time has passed: pick another one."));
            };
            match app.reminders.add(message, due.unix_timestamp()) {
                Some(r) => Reply::Update(reminder_set_view(&r)),
                None => Reply::Update(View::text(NO_LONGER_KNOWN)),
            }
        }
        ("remind-other", Some(message)) => Reply::Modal {
            custom_id: format!("cinder:remind-at:{message}"),
            title: "Remind me".into(),
            components: vec![row(vec![json!({
                "type": 4,
                "custom_id": "when",
                "label": "When?",
                "style": 1,
                "min_length": 1,
                "max_length": 40,
                "required": true,
                "placeholder": "45m, 2h, 18:30, tomorrow 9:00, 2026-12-24 10:00",
            })])],
        },
        ("remind-cancel", Some(id)) => {
            Reply::Update(View::text(if app.reminders.cancel(id.parse().unwrap_or_default()) {
                "🗑️ Reminder cancelled."
            } else {
                "This reminder was already shown or cancelled."
            }))
        }
        ("remind-cancel-list", Some(id)) => {
            let note = if app.reminders.cancel(id.parse().unwrap_or_default()) {
                "🗑️ Reminder cancelled."
            } else {
                "Already shown or cancelled."
            };
            Reply::Update(reminders_view(app, Some(note)))
        }
        ("remind-cancel-pick", _) => {
            let id = data["values"][0].as_str().and_then(|v| v.parse().ok()).unwrap_or_default();
            let note =
                if app.reminders.cancel(id) { "🗑️ Reminder cancelled." } else { "Already shown or cancelled." };
            Reply::Update(reminders_view(app, Some(note)))
        }
        ("reminders", _) => Reply::Update(reminders_view(app, None)),
        ("remind-done", _) => Reply::Update(View::text("✅ Done.")),
        ("online-toggle", Some(id)) => {
            let id: u64 = id.parse().unwrap_or_default();
            let name = crate::plugins::online::name_of(app, id);
            let watching = crate::plugins::online::toggle(app, id, &name);
            Reply::Update(online_view(id, &name, watching))
        }
        ("help", _) => Reply::Update(help_view()),
        ("readall", _) => {
            // The ack can take a moment: the panel says it started.
            let app2 = app.clone();
            tokio::spawn(async move {
                let text = read_all_text(&app2).await;
                app2.notify("cinder", &text.replace("**", ""));
            });
            Reply::Update(home(app, Some("✅ Marking every server channel as read…")))
        }
        _ => Reply::Update(home(app, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_app_to_the_index_once() {
        let index = json!({ "applications": [], "application_commands": [], "version": "1" });
        let patched = patch_command_index(&serde_json::to_vec(&index).unwrap()).unwrap();
        let v: Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(v["applications"][0]["id"], APP_ID.to_string());
        let names: Vec<&str> =
            v["application_commands"].as_array().unwrap().iter().filter_map(|c| c["name"].as_str()).collect();
        assert!(names.contains(&"cinder") && names.contains(&FORGET_MESSAGE));
        assert!(patch_command_index(&patched).is_none());
        assert!(patch_command_index(b"{}").is_none());
    }

    #[test]
    fn command_ids_are_unique() {
        let mut ids = std::collections::HashSet::new();
        for c in commands() {
            assert!(ids.insert(c["id"].as_str().unwrap().to_string()));
        }
    }

    #[test]
    fn reads_interactions_in_both_formats() {
        let json_body = br#"{"type":2,"application_id":"1337000000000000001","nonce":"5"}"#;
        assert!(is_ours(&interaction_payload("application/json", json_body).unwrap()));
        let multipart = "--X\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\r\n{\"type\":3,\"application_id\":\"42\"}\r\n--X--\r\n";
        let p = interaction_payload("multipart/form-data; boundary=X", multipart.as_bytes()).unwrap();
        assert_eq!(p["type"], 3);
        assert!(!is_ours(&p));
    }

    #[test]
    fn recognises_the_icon() {
        assert!(is_icon_path(&format!("/app-icons/{APP_ID}/{ICON_HASH}.png")));
        assert!(is_icon_path(&format!("/avatars/{APP_ID}/{ICON_HASH}.webp")));
        assert!(!is_icon_path("/avatars/42/abc.png"));
        assert!(icon_png().starts_with(b"\x89PNG"));
    }

    #[test]
    fn welcome_message_fits_discord_limits() {
        let view = welcome_view();
        assert!(view.content.chars().count() <= 2000);
        assert!(view.content.contains(env!("CARGO_PKG_VERSION")));
        assert!(!whats_new().is_empty(), "CHANGELOG.md has an entry for this version, or Unreleased");
        assert!(whats_new().iter().all(|line| !line.contains("](")), "links are turned into text");
        assert_eq!(view.components.len(), 1);
        assert!(view.components[0]["components"].as_array().unwrap().len() <= 5);
    }

    #[test]
    fn only_here_view_fits_discord_limits_and_toggles() {
        let app = App::for_tests();
        for m in Mod::all() {
            settings::set_mod(&app, m, true);
        }
        for (guild, chat) in [(Some(5), false), (Some(5), true), (None, true)] {
            let view = here_view(&app, guild, 9, chat, 0);
            assert!(view.components.len() <= 5);
            assert!(view.content.chars().count() <= 2000);
            for r in &view.components {
                assert!(r["components"].as_array().unwrap().len() <= 5);
            }
        }
        scopes::set(&app, 5, "Test", "logger", true);
        assert!(here_view(&app, Some(5), 9, false, 0).content.contains("⛔"));
        assert!(!here_view(&app, Some(5), 9, true, 0).content.contains("⛔"), "the channel has its own list");
    }

    /// Every entry of the right-click menus gets its own answer (not "Unknown
    /// action"), whatever kind of command it is. Without Discord's headers,
    /// the ones that call the API fail at once: nothing goes out.
    #[test]
    fn every_right_click_command_is_answered() {
        let app = App::for_tests();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for cmd in commands().iter().filter(|c| c["type"] != CHAT_INPUT) {
            let name = cmd["name"].as_str().unwrap();
            let payload = json!({
                "type": APPLICATION_COMMAND,
                "application_id": APP_ID.to_string(),
                "channel_id": "7",
                "guild_id": "5",
                "data": {
                    "type": cmd["type"],
                    "name": name,
                    "target_id": "42",
                    "resolved": {
                        "messages": { "42": { "id": "42", "channel_id": "7", "content": "hi", "author": { "id": "3" } } },
                        "users": { "42": { "id": "42", "username": "friend" } },
                    },
                },
            });
            let answer = match rt.block_on(respond(&app, &payload)) {
                Reply::Message(view) | Reply::Update(view) => view.content,
                Reply::Modal { title, .. } => title,
            };
            assert!(!answer.starts_with("Unknown action"), "{name}: {answer}");
        }
    }

    #[test]
    fn reminder_views_fit_discord_limits() {
        let app = App::for_tests();
        let long = "word ".repeat(400);
        let msg = json!({ "id": "7", "channel_id": "3", "content": long, "author": { "username": "[x](y)" } });
        app.reminders.draft(7, Draft::of(&msg, 3, Some(5)));
        for i in 0..30 {
            app.reminders.add(7, 2_000_000_000 + i).unwrap();
        }
        let check = |view: &View| {
            assert!(view.content.chars().count() <= 2000);
            assert!(view.components.len() <= 5);
            for r in &view.components {
                let items = r["components"].as_array().unwrap();
                assert!(items.len() <= 5);
                for c in items {
                    assert!(c["custom_id"].as_str().is_none_or(|id| id.len() <= 100));
                    assert!(c["label"].as_str().is_none_or(|l| l.chars().count() <= 80));
                    for o in c["options"].as_array().into_iter().flatten() {
                        assert!(o["label"].as_str().unwrap().chars().count() <= 100);
                        assert!(o["description"].as_str().unwrap().chars().count() <= 100);
                    }
                    assert!(c["options"].as_array().is_none_or(|o| o.len() <= 25));
                }
            }
        };
        check(&remind_view(u64::MAX));
        let list = reminders_view(&app, Some("note"));
        check(&list);
        assert!(!list.content.contains("[x]"), "brackets would break the links");
        let r = &app.reminders.upcoming()[0];
        check(&reminder_set_view(r));
    }

    #[test]
    fn panel_fits_discord_limits() {
        let app = App::for_tests();
        let view = home(&app, None);
        assert!(view.components.len() <= 5);
        for c in Category::ALL {
            let view = category_view(&app, c, 0, None);
            assert!(view.components.len() <= 5, "{}", c.id());
            assert!(view.content.chars().count() <= 2000, "{}", c.id());
            for r in &view.components {
                assert!(r["components"].as_array().unwrap().len() <= 5);
            }
        }
    }

    /// The rich layout of every panel fits Discord's limits, on every page.
    #[test]
    fn rich_panels_fit_discord_limits() {
        let app = App::for_tests();
        for m in Mod::all() {
            settings::set_mod(&app, m, true);
        }
        let check = |view: &View, what: &str| {
            assert!(!view.rich.is_empty(), "{what} has a rich panel");
            assert!(
                rich_ui::fits(&view.rich),
                "{what}: {} components, {} characters",
                rich_ui::count(&view.rich),
                rich_ui::text_len(&view.rich)
            );
        };
        check(&home(&app, Some("note")), "home");
        for c in Category::ALL {
            for page in 0..Mod::in_category(c).count().div_ceil(PAGE) {
                check(&category_view(&app, c, page, Some("note")), c.id());
            }
        }
        for (guild, chat) in [(Some(5), false), (Some(5), true), (None, true)] {
            for page in 0..scopes::SCOPABLE.len().div_ceil(PAGE) {
                check(&here_view(&app, guild, 9, chat, page), "here");
            }
        }
        check(&welcome_view(), "welcome");
        check(&online_view(42, "Ann", true), "online alerts");
        let msg =
            json!({ "id": "7", "channel_id": "3", "content": "word ".repeat(400), "author": { "username": "x" } });
        app.reminders.draft(7, Draft::of(&msg, 3, Some(5)));
        for i in 0..30 {
            app.reminders.add(7, 2_000_000_000 + i).unwrap();
        }
        check(&reminders_view(&app, Some("note")), "reminders");
    }

    /// Every mod of a category is on one of its pages, and a page past the
    /// end shows the last one.
    #[test]
    fn category_pages_show_every_mod() {
        let app = App::for_tests();
        for c in Category::ALL {
            let mods: Vec<Mod> = Mod::in_category(c).collect();
            let (count, _) = pages(mods.len(), 0);
            let shown: String = (0..count)
                .map(|page| serde_json::to_string(&category_view(&app, c, page, None).rich).unwrap())
                .collect();
            for m in &mods {
                assert_eq!(shown.matches(&format!("cinder:toggle:{}\"", m.id())).count(), 1, "{}", m.id());
            }
            let last = serde_json::to_string(&category_view(&app, c, count - 1, None).rich).unwrap();
            assert_eq!(serde_json::to_string(&category_view(&app, c, 99, None).rich).unwrap(), last);
        }
        assert_eq!((page_of(PAGE - 1), page_of(PAGE)), (0, 1));
        assert_eq!(pages(0, 3), (1, 0));
        assert!(page_buttons(0, 1, |p| p.to_string()).is_empty());
    }

    #[test]
    fn messages_use_the_rich_layout_unless_turned_off() {
        let app = App::for_tests();
        let payload =
            json!({ "data": { "name": "cinder", "type": CHAT_INPUT, "options": [{ "type": 1, "name": "menu" }] } });
        let view = home(&app, None);
        let msg = message(&app, &payload, "1", 7, 8, &view);
        assert_eq!(msg["flags"], EPHEMERAL | rich_ui::IS_COMPONENTS_V2);
        assert_eq!(msg["content"], "");
        assert_eq!(msg["embeds"], json!([]));
        assert_eq!(msg["components"][0]["type"], 17);
        assert_eq!(msg["components"][0]["id"], 1, "components are numbered");
        let boxed = message(&app, &payload, "1", 7, 8, &View::text("hello"));
        assert_eq!(boxed["components"][0]["components"][0]["content"], "hello", "plain answers are boxed too");
        let huge = View::text("a".repeat(rich_ui::MAX_TEXT + 1));
        assert_eq!(message(&app, &payload, "1", 7, 8, &huge)["flags"], EPHEMERAL, "too long: classic layout");
        settings::update(&app, |c| c.general.rich_panels = false);
        let classic = message(&app, &payload, "1", 7, 8, &view);
        assert_eq!(classic["flags"], EPHEMERAL);
        assert!(classic["content"].as_str().unwrap().contains("cinder"));
        assert_eq!(classic["components"][0]["type"], 1);
    }

    #[test]
    fn whats_new_shows_whole_first_sentences() {
        let rich = "**Rich panels**: cinder's messages use Discord's newer layout, drawn by Discord itself. `/cinder menu` is a box.";
        assert_eq!(
            headline(rich, 200),
            "**Rich panels**: cinder's messages use Discord's newer layout, drawn by Discord itself."
        );
        let long = format!("**Name**: {} `/cinder menu` and more words here", "word ".repeat(30));
        let cut = headline(&long, 160);
        assert!(cut.ends_with('…') && cut.chars().count() <= 161, "{cut}");
        assert_eq!(cut.matches('`').count() % 2, 0, "no open code: {cut}");
        assert_eq!(headline("**Bold that never ends and goes on", 12), "…", "no open bold");
        assert_eq!(headline("Short.", 200), "Short.");
    }

    /// Every mod's panel fits Discord's limits on every page, and every
    /// window to edit an option is one Discord accepts.
    #[test]
    fn mod_panels_and_windows_fit_discord_limits() {
        let app = App::for_tests();
        let cfg = app.cfg();
        for m in Mod::all() {
            for page in 0..m.info().options.len().div_ceil(PAGE).max(1) {
                let view = mod_view(&app, m, page, Some("note"));
                assert!(
                    rich_ui::fits(&view.rich),
                    "{}: {} components, {} characters",
                    m.id(),
                    rich_ui::count(&view.rich),
                    rich_ui::text_len(&view.rich)
                );
                assert!(view.content.chars().count() <= 2000, "{}", m.id());
            }
            for (i, o) in m.info().options.iter().enumerate() {
                if let Reply::Modal { title, components, custom_id } = option_window(m, i, o, &cfg) {
                    let input = &components[0]["components"][0];
                    assert!(title.chars().count() <= 45 && custom_id.len() <= 100, "{}", o.path);
                    assert!(input["label"].as_str().unwrap().chars().count() <= 45, "{}", o.path);
                    assert!(input["placeholder"].as_str().is_none_or(|p| p.chars().count() <= 100), "{}", o.path);
                }
            }
        }
    }

    fn click(app: &Arc<App>, custom_id: &str, values: Value) -> View {
        let payload = json!({ "type": MESSAGE_COMPONENT, "data": { "custom_id": custom_id, "values": values } });
        match component(app, &payload, Some(7)) {
            Reply::Update(view) | Reply::Message(view) => view,
            Reply::Modal { title, .. } => View::text(format!("window: {title}")),
        }
    }

    #[test]
    fn options_change_from_the_mod_panel() {
        let app = App::for_tests();
        let find = |pick: fn(&OptKind) -> bool| {
            Mod::all()
                .find_map(|m| m.info().options.iter().position(|o| pick(&o.kind)).map(|i| (m, i, &m.info().options[i])))
                .unwrap()
        };
        // A switch.
        let (m, i, o) = find(|k| matches!(k, OptKind::Bool));
        let before = settings::get_option(&app.cfg(), o.path).unwrap();
        click(&app, &format!("cinder:opt:{}:{i}", m.id()), json!(null));
        assert_ne!(settings::get_option(&app.cfg(), o.path).unwrap(), before);
        // A choice, only among its choices.
        let (m, i, o) = find(|k| matches!(k, OptKind::Select { .. }));
        let OptKind::Select { choices } = o.kind else { unreachable!() };
        let last = choices.last().unwrap().0;
        click(&app, &format!("cinder:optsel:{}:{i}", m.id()), json!([last]));
        assert_eq!(settings::get_option(&app.cfg(), o.path).unwrap(), json!(last));
        let view = click(&app, &format!("cinder:optsel:{}:{i}", m.id()), json!(["not-a-choice"]));
        assert!(view.rich[0].to_string().contains("Unknown choice"));
        assert_eq!(settings::get_option(&app.cfg(), o.path).unwrap(), json!(last));
        // A number, in a window.
        let (m, i, o) = find(|k| matches!(k, OptKind::Number { .. }));
        assert!(click(&app, &format!("cinder:optedit:{}:{i}", m.id()), json!(null)).content.starts_with("window: "));
        let OptKind::Number { min, max } = o.kind else { unreachable!() };
        let submit = |text: String| {
            let payload = json!({ "type": MODAL_SUBMIT, "message_id": "9", "data": {
                "custom_id": format!("cinder:optset:{}:{i}", m.id()),
                "components": [{ "type": 1, "components": [{ "type": 4, "custom_id": "value", "value": text }] }],
            }});
            match option_submitted(&app, &payload) {
                Reply::Update(view) => view.rich[0].to_string(),
                _ => panic!("the panel is updated in place"),
            }
        };
        assert!(submit((max + 1).to_string()).contains("pick a number"));
        assert!(submit(min.to_string()).contains("saved"));
        assert_eq!(settings::get_option(&app.cfg(), o.path).unwrap(), json!(min));
        // The category's menu opens a mod's panel.
        let view = click(&app, "cinder:options-of", json!([m.id()]));
        assert!(view.rich[0].to_string().contains(&format!("cinder:modtoggle:{}:", m.id())));
    }

    #[test]
    fn secrets_are_not_shown() {
        assert!(is_secret("music.lastfm_api_key"));
        assert!(!is_secret("keywords.words"));
        assert_eq!(option_preview(&json!("abc"), true), "•••••• (set)");
        assert_eq!(option_preview(&json!(""), true), "(empty)");
        assert_eq!(option_preview(&json!(["a", "b", "c"]), false), "`a` and 2 more");
        let key = Mod::all().flat_map(|m| m.info().options.iter()).find(|o| is_secret(o.path)).unwrap();
        assert_eq!(option_from_window(key, "  "), Ok(None), "empty keeps the key");
    }
}
