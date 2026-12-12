//! Decrypted HTTPS requests: relayed to Discord, with the plugins' changes on
//! a few routes.

use std::convert::Infallible;
use std::sync::Arc;

use anyhow::Result;
use bytes::Bytes;
use futures_util::TryStreamExt;
use http::header::{self, HeaderName};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use tracing::{debug, info, warn};

use crate::cdn_cache::{self, AttachmentKey};
use crate::plugins::{
    commands, discord_app, external, message_logger, mutual_groups, outgoing, received, silent_typing,
};
use crate::state::App;
use crate::util::{percent_decode, snowflake};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = UnsyncBoxBody<Bytes, BoxError>;

pub fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into()).map_err(|never: Infallible| -> BoxError { match never {} }).boxed_unsync()
}

pub fn empty() -> Body {
    full(Bytes::new())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    Typing {
        channel_id: u64,
    },
    MessageList {
        channel_id: u64,
    },
    SendMessage {
        channel_id: u64,
    },
    EditMessage {
        channel_id: u64,
        message_id: u64,
    },
    DeleteMessage {
        channel_id: u64,
        message_id: u64,
    },
    /// Upload slots asked before sending files.
    UploadSlots {
        channel_id: u64,
    },
    Reaction {
        channel_id: u64,
        message_id: u64,
        emoji: String,
    },
    Profile {
        user_id: u64,
    },
    /// The apps and commands Phoenix shows (cinder's app is added).
    CommandIndex,
    /// Details about apps, by id.
    PublicApplications,
    /// A slash command, menu entry or button was used.
    Interaction,
    /// Picture of cinder's app, served locally.
    AppIcon,
    /// Discord's analytics (NoTrack).
    Telemetry,
    /// Nitro offers and Quests.
    Promotions,
    /// A USRBG banner cinder put in a profile (the user's id).
    UsrbgBanner(u64),
    Attachment(AttachmentKey),
    Other,
}

fn is_api_host(host: &str) -> bool {
    matches!(host, "discord.com" | "ptb.discord.com" | "canary.discord.com")
}

fn is_cdn_host(host: &str) -> bool {
    matches!(host, "cdn.discordapp.com" | "media.discordapp.net")
}

/// `/api/v9/channels/1` → `/channels/1`.
fn strip_api_prefix(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api")?;
    if let Some(after_v) = rest.strip_prefix("/v") {
        let end = after_v.find('/').unwrap_or(after_v.len());
        if end > 0 && after_v[..end].bytes().all(|b| b.is_ascii_digit()) {
            return Some(&after_v[end..]);
        }
    }
    Some(rest)
}

impl Route {
    pub fn classify(host: &str, method: &Method, path: &str, query: Option<&str>) -> Route {
        if is_api_host(host) {
            let Some(rest) = strip_api_prefix(path) else { return Route::Other };
            let segs: Vec<&str> = rest.trim_matches('/').split('/').collect();
            let id = |s: &str| s.parse::<u64>().ok();
            return match (method.as_str(), segs.as_slice()) {
                ("POST", ["channels", c, "typing"]) => {
                    id(c).map_or(Route::Other, |channel_id| Route::Typing { channel_id })
                }
                ("GET", ["channels", c, "messages"]) => {
                    id(c).map_or(Route::Other, |channel_id| Route::MessageList { channel_id })
                }
                ("POST", ["channels", c, "messages"]) => {
                    id(c).map_or(Route::Other, |channel_id| Route::SendMessage { channel_id })
                }
                ("PATCH", ["channels", c, "messages", m]) => match (id(c), id(m)) {
                    (Some(channel_id), Some(message_id)) => Route::EditMessage { channel_id, message_id },
                    _ => Route::Other,
                },
                ("DELETE", ["channels", c, "messages", m]) => match (id(c), id(m)) {
                    (Some(channel_id), Some(message_id)) => Route::DeleteMessage { channel_id, message_id },
                    _ => Route::Other,
                },
                ("POST", ["channels", c, "attachments"]) => {
                    id(c).map_or(Route::Other, |channel_id| Route::UploadSlots { channel_id })
                }
                ("PUT", ["channels", c, "messages", m, "reactions", emoji, "@me"]) => match (id(c), id(m)) {
                    (Some(channel_id), Some(message_id)) => {
                        Route::Reaction { channel_id, message_id, emoji: percent_decode(emoji) }
                    }
                    _ => Route::Other,
                },
                ("GET", ["users", u, "profile"]) => id(u).map_or(Route::Other, |user_id| Route::Profile { user_id }),
                ("GET", ["users", "@me", "application-command-index"]) => Route::CommandIndex,
                ("GET", ["applications", "public"]) => Route::PublicApplications,
                ("POST", ["interactions"]) => Route::Interaction,
                ("POST", ["science"] | ["track"] | ["metrics"] | ["metrics", "v2"]) => Route::Telemetry,
                ("GET", ["outbound-promotions", ..] | ["quests", "@me"]) => Route::Promotions,
                _ => Route::Other,
            };
        }
        if is_cdn_host(host) && method == Method::GET && discord_app::is_icon_path(path) {
            return Route::AppIcon;
        }
        if let Some(user) = external::usrbg_path(path).filter(|_| is_cdn_host(host)) {
            return Route::UsrbgBanner(user);
        }
        if is_cdn_host(host) && method == Method::GET {
            if let Some(key) = AttachmentKey::from_request(host, path, query) {
                return Route::Attachment(key);
            }
        }
        Route::Other
    }

    /// The chat a request is about (opened, typed in, sent to…).
    fn channel_id(&self) -> Option<u64> {
        match self {
            Route::Typing { channel_id }
            | Route::MessageList { channel_id }
            | Route::SendMessage { channel_id }
            | Route::EditMessage { channel_id, .. }
            | Route::DeleteMessage { channel_id, .. }
            | Route::UploadSlots { channel_id }
            | Route::Reaction { channel_id, .. } => Some(*channel_id),
            _ => None,
        }
    }

    /// Routes whose JSON response is rewritten (an uncompressed response is then requested).
    fn rewrites_json(&self, app: &App) -> bool {
        let cfg = app.cfg();
        match self {
            Route::MessageList { .. } => {
                cfg.message_logger.enabled
                    || cfg.mods.no_blocked_messages
                    || cfg.mods.reveal_spoilers
                    || cfg.mods.show_likely_spam
                    || cfg.mods.message_filters
            }
            Route::Profile { .. } => {
                cfg.mutual_groups.enabled || received::changes_profiles(app) || external::changes_profiles(app)
            }
            Route::CommandIndex | Route::PublicApplications => true,
            Route::Promotions => cfg.mods.block_promotions,
            Route::EditMessage { .. } => cfg.message_logger.enabled && cfg.message_logger.log_edits,
            _ => false,
        }
    }
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

pub async fn handle(req: Request<Incoming>, host: String, app: Arc<App>) -> Result<Response<Body>> {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().map(str::to_string);
    let route = Route::classify(&host, &parts.method, &path, query.as_deref());
    if let Some(channel) = route.channel_id() {
        // The chat you are in: reminders show there.
        app.reminders.saw_channel(channel);
    }
    if app.safe.is_active() {
        return relay_unchanged(parts, body, &host, &app, &route).await;
    }
    if app.verbose {
        debug!(target: "cinder::http", "{} {host}{path}", parts.method);
    }
    if is_api_host(&host) {
        mutual_groups::maybe_refresh_private_channels(&app, &parts.headers);
        app.api_auth.remember(&host, &parts.headers);
        note_own_action(&app, &parts.method, &path);
    }

    if let Route::Typing { channel_id } = route {
        if silent_typing::should_block(&app, channel_id) {
            return Ok(Response::builder().status(StatusCode::NO_CONTENT).body(empty())?);
        }
    }

    // 🗑️ reaction on a message with a history: forget it, nothing goes to Discord.
    if let Route::Reaction { channel_id, message_id, emoji } = &route {
        if commands::is_trash_emoji(emoji) {
            match commands::forget_message(&app, *message_id) {
                Ok(true) => {
                    commands::remove_own_reaction(&app, *channel_id, *message_id, emoji);
                    return Ok(Response::builder().status(StatusCode::NO_CONTENT).body(empty())?);
                }
                Ok(false) => {}
                Err(e) => warn!("forgetting a message: {e:#}"),
            }
        }
    }

    if is_api_host(&host) {
        dev_dump::probe(&app, &host, &parts.headers);
    }
    if let Route::AppIcon = route {
        let png = discord_app::icon_png();
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .header(header::CONTENT_LENGTH, png.len())
            .header(header::CACHE_CONTROL, "public, max-age=86400")
            .body(full(png))?);
    }

    if let Route::UsrbgBanner(user) = route {
        return Ok(match external::usrbg_picture(user).await {
            Ok((ct, bytes)) => {
                app.health.acted("usrbg");
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, ct)
                    .header(header::CONTENT_LENGTH, bytes.len())
                    .header(header::CACHE_CONTROL, "public, max-age=86400")
                    .body(full(bytes))?
            }
            Err(_) => Response::builder().status(StatusCode::NOT_FOUND).body(empty())?,
        });
    }

    if let Route::Telemetry = route {
        if app.cfg().mods.no_track {
            app.health.acted("no-track");
            return Ok(Response::builder().status(StatusCode::NO_CONTENT).body(empty())?);
        }
    }

    let dump = dev_dump::wanted(&path);
    let rewrite = route.rewrites_json(&app) || dump.is_some();
    let body_bytes = body.collect().await?.to_bytes();
    if let Some(name) = &dump {
        dev_dump::save(name, "request", &body_bytes);
    }

    // cinder's own app: answered here, never sent to Discord.
    if let Route::Interaction = route {
        let content_type = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
        if let Some(payload) = discord_app::interaction_payload(content_type, &body_bytes).filter(discord_app::is_ours)
        {
            discord_app::handle(&app, payload);
            return Ok(Response::builder().status(StatusCode::NO_CONTENT).body(empty())?);
        }
    }

    // `!cinder …` command: handled here, never sent to Discord.
    if let Route::SendMessage { channel_id } = route {
        if let Some(resp) = run_command(&app, channel_id, &parts.headers, &body_bytes)? {
            return Ok(resp);
        }
    }
    // Messages you send or edit: links cleaned…
    let body_bytes = match route {
        Route::SendMessage { channel_id } => outgoing::rewrite(&app, &parts.headers, body_bytes, Some(channel_id)),
        Route::EditMessage { channel_id, message_id } => {
            // The previous versions cinder shows above the message stay out of the edit.
            let body_bytes =
                message_logger::clean_edit(&app, message_id, &body_bytes).map(Bytes::from).unwrap_or(body_bytes);
            outgoing::rewrite(&app, &parts.headers, body_bytes, Some(channel_id))
        }
        Route::UploadSlots { channel_id } => outgoing::rewrite_upload_slots(&app, body_bytes, channel_id),
        _ => body_bytes,
    };

    // Attachments of deleted messages carry a marker: it is removed before
    // going to Discord, and the image is tinted red on the way back.
    let (upstream_query, deleted_attachment) = match route {
        Route::Attachment(_) => cdn_cache::strip_marker(query.as_deref()),
        _ => (query.clone(), false),
    };
    let upstream_query = cdn_query(&app, &host, &path, upstream_query);
    // A message you delete: was it already kept by cinder after a deletion?
    let already_deleted = match route {
        Route::DeleteMessage { message_id, .. } => {
            app.store.get(message_id).ok().flatten().is_some_and(|stored| stored.deleted)
        }
        _ => false,
    };
    let url = match &upstream_query {
        Some(q) => format!("https://{host}{path}?{q}"),
        None => format!("https://{host}{path}"),
    };

    let mut upstream_req = app.http.request(parts.method.clone(), &url);
    for (name, value) in parts.headers.iter() {
        if is_hop_by_hop(name) || name == header::HOST || name == header::CONTENT_LENGTH {
            continue;
        }
        if rewrite && name == header::ACCEPT_ENCODING {
            continue;
        }
        upstream_req = upstream_req.header(name, value);
    }
    if rewrite {
        upstream_req = upstream_req.header(header::ACCEPT_ENCODING, "identity");
    }
    if !(body_bytes.is_empty() && matches!(parts.method, Method::GET | Method::HEAD)) {
        upstream_req = upstream_req.body(body_bytes);
    }

    let sent = upstream_req.send().await;
    if let (Route::Attachment(key), true) = (&route, deleted_attachment) {
        app.health.acted("attachments");
        return serve_deleted_attachment(&app, key, sent.ok()).await;
    }
    let upstream = match sent {
        Ok(resp) => resp,
        Err(e) => {
            if let Route::Attachment(key) = &route {
                if let Some(resp) = cached_attachment(&app, key) {
                    return Ok(resp);
                }
            }
            return Err(e.into());
        }
    };
    let status = upstream.status();
    if let (Route::MessageList { channel_id }, true) = (&route, status.is_success()) {
        // A chat was opened: right after an install or an update, cinder says hello there.
        discord_app::welcome_once(&app, *channel_id);
    }
    if let Route::DeleteMessage { channel_id, message_id } = route {
        if already_deleted && (status.is_success() || status == StatusCode::NOT_FOUND) {
            // Deleting a message cinder kept after its deletion forgets it,
            // instead of Discord's "Unknown Message".
            if let Err(e) = commands::forget_message(&app, message_id) {
                warn!("message logger (forget): {e:#}");
            }
            return Ok(Response::builder().status(StatusCode::NO_CONTENT).body(empty())?);
        }
        if status.is_success() {
            keep_own_deleted(&app, channel_id, message_id);
        }
    }

    match &route {
        _ if dump.is_some() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            if let Some(name) = &dump {
                dev_dump::save(name, &format!("response-{}", status.as_u16()), &bytes);
            }
            bytes_response(status, &headers, bytes)
        }
        Route::MessageList { channel_id } if rewrite && status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = message_logger::patch_message_list(&app, *channel_id, query.as_deref(), &bytes)
                .unwrap_or_else(|e| {
                    warn!("message logger (history): {e:#}");
                    None
                });
            let bytes = patched.map(Bytes::from).unwrap_or(bytes);
            let patched = received::patch_message_list(&app, &bytes);
            bytes_response(status, &headers, patched.map(Bytes::from).unwrap_or(bytes))
        }
        Route::EditMessage { .. } if rewrite && status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = message_logger::patch_edit_response(&app, &bytes);
            bytes_response(status, &headers, patched.map(Bytes::from).unwrap_or(bytes))
        }
        Route::Promotions if rewrite && status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let emptied = empty_promotions(&bytes);
            if emptied.is_some() {
                app.health.acted("no-promotions");
            }
            bytes_response(status, &headers, emptied.map(Bytes::from).unwrap_or(bytes))
        }
        Route::CommandIndex if status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = discord_app::patch_command_index(&bytes);
            bytes_response(status, &headers, patched.map(Bytes::from).unwrap_or(bytes))
        }
        Route::PublicApplications if status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = discord_app::patch_public_applications(query.as_deref(), &bytes);
            bytes_response(status, &headers, patched.map(Bytes::from).unwrap_or(bytes))
        }
        Route::Profile { user_id } if rewrite && status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = mutual_groups::patch_profile(&app, *user_id, &bytes).unwrap_or_else(|e| {
                warn!("mutual groups: {e:#}");
                None
            });
            let bytes = patched.map(Bytes::from).unwrap_or(bytes);
            let bytes = received::patch_profile(&app, *user_id, &bytes).map(Bytes::from).unwrap_or(bytes);
            let patched = if external::changes_profiles(&app) {
                external::patch_profile(&app, *user_id, &bytes).await
            } else {
                None
            };
            bytes_response(status, &headers, patched.map(Bytes::from).unwrap_or(bytes))
        }
        Route::Attachment(key) if app.attachments.enabled() => {
            let cacheable = status == StatusCode::OK
                && !parts.headers.contains_key(header::RANGE)
                && !is_encoded(upstream.headers())
                && upstream.content_length().is_some_and(|len| len <= app.attachments.max_file_bytes());
            if cacheable {
                let headers = upstream.headers().clone();
                let bytes = upstream.bytes().await?;
                let ct = headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream");
                match app.attachments.store(key, ct, &bytes) {
                    Ok(()) => app.health.acted("attachments"),
                    Err(e) => debug!("attachment cache: {e}"),
                }
                return bytes_response(status, &headers, bytes);
            }
            if matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::GONE) {
                if let Some(resp) = cached_attachment(&app, key) {
                    return Ok(resp);
                }
            }
            passthrough(upstream)
        }
        _ => passthrough(upstream),
    }
}

/// One of your messages, just deleted from Phoenix: shown again as deleted.
/// Phoenix may take it off the screen by itself on Discord's answer, so it is
/// removed (if still there) and added back once Phoenix has handled that answer.
fn keep_own_deleted(app: &Arc<App>, channel_id: u64, message_id: u64) {
    let msg = match message_logger::deleted_by_you(app, message_id) {
        Ok(Some(msg)) => msg,
        Ok(None) => return,
        Err(e) => {
            warn!("message logger (your deletion): {e:#}");
            return;
        }
    };
    info!("🗑️  your deleted message kept (channel {channel_id})");
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(OWN_DELETE_DELAY).await;
        let mut gone = serde_json::json!({ "id": message_id.to_string(), "channel_id": channel_id.to_string() });
        if let Some(guild) = msg.get("guild_id").filter(|g| !g.is_null()) {
            gone["guild_id"] = guild.clone();
        }
        app.inject("MESSAGE_DELETE", gone);
        app.inject("MESSAGE_CREATE", msg);
    });
}

/// How long Phoenix gets to handle Discord's answer to a deletion.
const OWN_DELETE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Attachment of a deleted message: from Discord if still available, otherwise
/// from the cache, tinted red when it is an image.
async fn serve_deleted_attachment(
    app: &App,
    key: &AttachmentKey,
    upstream: Option<reqwest::Response>,
) -> Result<Response<Body>> {
    let mut found: Option<(String, Vec<u8>)> = None;
    if let Some(resp) = upstream.filter(|r| r.status() == StatusCode::OK && !is_encoded(r.headers())) {
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = resp.bytes().await?.to_vec();
        if let Err(e) = app.attachments.store(key, &ct, &bytes) {
            debug!("attachment cache: {e}");
        }
        found = Some((ct, bytes));
    }
    let Some((ct, bytes)) = found.or_else(|| app.attachments.lookup(key)) else {
        return Ok(Response::builder().status(StatusCode::NOT_FOUND).body(empty())?);
    };
    let tint = app.cfg().message_logger.tint_deleted_attachments && ct.starts_with("image/") && !ct.contains("svg");
    let (ct, bytes) = match tint.then(|| cdn_cache::tint_red(&bytes)).flatten() {
        Some(png) => ("image/png".to_string(), png),
        None => (ct, bytes),
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "private, max-age=86400")
        .body(full(bytes))?)
}

/// Safe mode: the request goes to Discord as it is, and so does the answer.
/// Only `!cinder` commands are held back: they would be sent as messages.
async fn relay_unchanged(
    parts: http::request::Parts,
    body: Incoming,
    host: &str,
    app: &App,
    route: &Route,
) -> Result<Response<Body>> {
    let body_bytes = body.collect().await?.to_bytes();
    if let Route::SendMessage { .. } = route {
        let content = serde_json::from_slice::<serde_json::Value>(&body_bytes)
            .ok()
            .and_then(|v| v["content"].as_str().map(str::to_string))
            .unwrap_or_default();
        if commands::is_command(&content) {
            let answer = serde_json::json!({
                "message": "cinder's mods are paused (safe mode). Turn them back on from the cinder icon near the clock.",
                "code": 0,
            });
            return Ok(Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(full(serde_json::to_vec(&answer)?))?);
        }
    }
    let url = match parts.uri.query() {
        Some(q) => format!("https://{host}{}?{q}", parts.uri.path()),
        None => format!("https://{host}{}", parts.uri.path()),
    };
    let mut upstream_req = app.http.request(parts.method.clone(), &url);
    for (name, value) in parts.headers.iter() {
        if is_hop_by_hop(name) || name == header::HOST || name == header::CONTENT_LENGTH {
            continue;
        }
        upstream_req = upstream_req.header(name, value);
    }
    if !(body_bytes.is_empty() && matches!(parts.method, Method::GET | Method::HEAD)) {
        upstream_req = upstream_req.body(body_bytes);
    }
    passthrough(upstream_req.send().await?)
}

fn run_command(app: &Arc<App>, channel_id: u64, headers: &HeaderMap, body: &Bytes) -> Result<Option<Response<Body>>> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"));
    if !is_json {
        return Ok(None);
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(body) else { return Ok(None) };
    let Some(content) = payload["content"].as_str() else { return Ok(None) };
    let replied_to = snowflake(&payload["message_reference"]["message_id"]);
    let (text, ttl) = match replied_to {
        Some(target) => match commands::forget_by_reply(app, target, content)? {
            Some(answer) => answer,
            None if commands::is_command(content) => commands::run(app, channel_id, content)?,
            None => return Ok(None),
        },
        None if commands::is_command(content) => commands::run(app, channel_id, content)?,
        None => return Ok(None),
    };
    let msg = commands::reply(app, channel_id, &text, payload["nonce"].clone(), ttl);
    let bytes = serde_json::to_vec(&msg)?;
    Ok(Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(full(bytes))?,
    ))
}

/// Images in original quality (no resizing) and animated pictures that
/// always move, by changing the CDN query.
fn cdn_query(app: &App, host: &str, path: &str, query: Option<String>) -> Option<String> {
    let cfg = app.cfg();
    let q = query?;
    let mut pairs: Vec<(String, String)> = q
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (kv.to_string(), String::new()),
        })
        .collect();
    let before = pairs.len();
    let mut changed = false;
    if cfg.mods.original_images && host == "media.discordapp.net" && path.starts_with("/attachments/") {
        pairs.retain(|(k, _)| k != "width" && k != "height");
        changed = pairs.len() != before;
        if changed {
            app.health.acted("original-images");
        }
    }
    let animated_hash = path.rsplit('/').next().is_some_and(|file| file.starts_with("a_"));
    if cfg.mods.always_animate && animated_hash {
        for (k, v) in &mut pairs {
            if k == "animated" && v == "false" {
                *v = "true".into();
                changed = true;
                app.health.acted("always-animate");
            }
        }
    }
    if !changed {
        return Some(q);
    }
    Some(
        pairs
            .iter()
            .map(|(k, v)| if v.is_empty() { k.clone() } else { format!("{k}={v}") })
            .collect::<Vec<_>>()
            .join("&"),
    )
}

/// Nitro offers and Quests: the lists come back empty.
fn empty_promotions(body: &[u8]) -> Option<Vec<u8>> {
    let mut v: serde_json::Value = serde_json::from_slice(body).ok()?;
    match &mut v {
        serde_json::Value::Array(list) if !list.is_empty() => list.clear(),
        serde_json::Value::Object(obj) => {
            let mut changed = false;
            for key in ["quests", "excluded_quests"] {
                if let Some(serde_json::Value::Array(list)) = obj.get_mut(key) {
                    changed |= !list.is_empty();
                    list.clear();
                }
            }
            if !changed {
                return None;
            }
        }
        _ => return None,
    }
    serde_json::to_vec(&v).ok()
}

/// Leaving a server or a group, or removing a friend, yourself: its event is
/// not notified as if someone else did it.
fn note_own_action(app: &App, method: &Method, path: &str) {
    if method != Method::DELETE {
        return;
    }
    let Some(rest) = strip_api_prefix(path) else { return };
    let segs: Vec<&str> = rest.trim_matches('/').split('/').collect();
    let (kind, id) = match segs.as_slice() {
        ["users", "@me", "relationships", id] => ("friend", id),
        ["users", "@me", "guilds", id] => ("guild", id),
        ["channels", id] => ("group", id),
        _ => return,
    };
    if let Ok(id) = id.parse() {
        received::note_own_action(app, kind, id);
    }
}

fn is_encoded(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
}

fn cached_attachment(app: &App, key: &AttachmentKey) -> Option<Response<Body>> {
    let (ct, bytes) = app.attachments.lookup(key)?;
    info!("🖼️  deleted attachment served from the cache ({})", key.attachment_id);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "private, max-age=86400")
        .body(full(bytes))
        .ok()
}

fn copy_headers(
    builder: http::response::Builder,
    headers: &HeaderMap,
    drop_body_headers: bool,
) -> http::response::Builder {
    let mut builder = builder;
    for (name, value) in headers {
        if is_hop_by_hop(name) {
            continue;
        }
        if drop_body_headers && (name == header::CONTENT_LENGTH || name == header::CONTENT_ENCODING) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder
}

fn bytes_response(status: StatusCode, headers: &HeaderMap, body: Bytes) -> Result<Response<Body>> {
    let builder =
        copy_headers(Response::builder().status(status), headers, true).header(header::CONTENT_LENGTH, body.len());
    Ok(builder.body(full(body))?)
}

fn passthrough(upstream: reqwest::Response) -> Result<Response<Body>> {
    let builder = copy_headers(Response::builder().status(upstream.status()), upstream.headers(), false);
    let stream = upstream.bytes_stream().map_ok(Frame::data).map_err(|e| -> BoxError { Box::new(e) });
    Ok(builder.body(BodyExt::boxed_unsync(StreamBody::new(stream)))?)
}

/// Development only: saves the bodies of chosen API routes to study what
/// Phoenix sends and expects. Off in release builds, and in debug builds
/// unless `CINDER_DUMP_DIR` and `CINDER_DUMP_MATCH` (comma-separated path
/// fragments) are set. Never use it with personal conversations.
mod dev_dump {
    /// The file name prefix for this path, when it must be dumped.
    pub fn wanted(path: &str) -> Option<String> {
        if !cfg!(debug_assertions) {
            return None;
        }
        let patterns = std::env::var("CINDER_DUMP_MATCH").ok()?;
        std::env::var_os("CINDER_DUMP_DIR")?;
        patterns.split(',').any(|p| !p.is_empty() && path.contains(p)).then(|| {
            let name: String = path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or_default();
            format!("{nanos}{name}")
        })
    }

    /// `CINDER_PROBE_PATHS` (comma-separated API paths): asks Discord for them
    /// once, with Phoenix's own headers, and saves the answers. The headers
    /// stay in memory and only go to the same Discord host.
    pub fn probe(app: &std::sync::Arc<crate::state::App>, host: &str, headers: &http::HeaderMap) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static DONE: AtomicBool = AtomicBool::new(false);
        if !cfg!(debug_assertions) || !headers.contains_key(http::header::AUTHORIZATION) {
            return;
        }
        let Ok(paths) = std::env::var("CINDER_PROBE_PATHS") else { return };
        if DONE.swap(true, Ordering::SeqCst) {
            return;
        }
        let (app, host) = (app.clone(), host.to_string());
        let keep = ["authorization", "user-agent", "x-super-properties", "x-discord-locale", "x-discord-timezone"];
        let headers: Vec<(http::HeaderName, http::HeaderValue)> =
            headers.iter().filter(|(n, _)| keep.contains(&n.as_str())).map(|(n, v)| (n.clone(), v.clone())).collect();
        tokio::spawn(async move {
            for path in paths.split(',').filter(|p| !p.is_empty()) {
                let mut req = app.http.get(format!("https://{host}/api/v9{path}"));
                for (n, v) in &headers {
                    req = req.header(n, v);
                }
                if let Ok(resp) = req.send().await {
                    let status = resp.status().as_u16();
                    if let Ok(bytes) = resp.bytes().await {
                        let name: String =
                            path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
                        save(&format!("probe{name}"), &format!("response-{status}"), &bytes);
                    }
                }
            }
        });
    }

    pub fn save(name: &str, part: &str, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some(dir) = std::env::var_os("CINDER_DUMP_DIR") {
            let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.{part}")), bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_routes() {
        let get = Method::GET;
        let post = Method::POST;
        assert_eq!(
            Route::classify("discord.com", &post, "/api/v9/channels/123/typing", None),
            Route::Typing { channel_id: 123 }
        );
        assert_eq!(
            Route::classify("discord.com", &get, "/api/v10/channels/123/messages", Some("limit=50")),
            Route::MessageList { channel_id: 123 }
        );
        assert_eq!(
            Route::classify("discord.com", &get, "/api/users/42/profile", Some("with_mutual_guilds=true")),
            Route::Profile { user_id: 42 }
        );
        assert_eq!(Route::classify("discord.com", &get, "/api/v9/users/@me/profile", None), Route::Other);
        assert_eq!(
            Route::classify("discord.com", &post, "/api/v9/channels/123/messages", None),
            Route::SendMessage { channel_id: 123 }
        );
        assert_eq!(
            Route::classify("discord.com", &Method::PATCH, "/api/v9/channels/123/messages/456", None),
            Route::EditMessage { channel_id: 123, message_id: 456 }
        );
        assert_eq!(
            Route::classify("discord.com", &Method::DELETE, "/api/v9/channels/123/messages/456", None),
            Route::DeleteMessage { channel_id: 123, message_id: 456 }
        );
        assert_eq!(
            Route::classify("discord.com", &Method::DELETE, "/api/v9/channels/123/messages/x", None),
            Route::Other
        );
        assert_eq!(
            Route::classify(
                "discord.com",
                &Method::PUT,
                "/api/v9/channels/1/messages/2/reactions/%F0%9F%97%91%EF%B8%8F/@me",
                None
            ),
            Route::Reaction { channel_id: 1, message_id: 2, emoji: "🗑️".to_string() }
        );
        assert!(matches!(
            Route::classify("cdn.discordapp.com", &get, "/attachments/1/2/a.png", None),
            Route::Attachment(_)
        ));
    }
}
