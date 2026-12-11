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
use crate::plugins::{commands, message_logger, mutual_groups, outgoing, silent_typing};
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
    Typing { channel_id: u64 },
    MessageList { channel_id: u64 },
    SendMessage { channel_id: u64 },
    EditMessage,
    Reaction { channel_id: u64, message_id: u64, emoji: String },
    Profile { user_id: u64 },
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
                ("PATCH", ["channels", _, "messages", _]) => Route::EditMessage,
                ("PUT", ["channels", c, "messages", m, "reactions", emoji, "@me"]) => match (id(c), id(m)) {
                    (Some(channel_id), Some(message_id)) => {
                        Route::Reaction { channel_id, message_id, emoji: percent_decode(emoji) }
                    }
                    _ => Route::Other,
                },
                ("GET", ["users", u, "profile"]) => id(u).map_or(Route::Other, |user_id| Route::Profile { user_id }),
                _ => Route::Other,
            };
        }
        if is_cdn_host(host) && method == Method::GET {
            if let Some(key) = AttachmentKey::from_request(host, path, query) {
                return Route::Attachment(key);
            }
        }
        Route::Other
    }

    /// Routes whose JSON response is rewritten (an uncompressed response is then requested).
    fn rewrites_json(&self, app: &App) -> bool {
        let cfg = app.cfg();
        match self {
            Route::MessageList { .. } => cfg.message_logger.enabled,
            Route::Profile { .. } => cfg.mutual_groups.enabled,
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
    if app.verbose {
        debug!(target: "cinder::http", "{} {host}{path}", parts.method);
    }
    if is_api_host(&host) {
        mutual_groups::maybe_refresh_private_channels(&app, &parts.headers);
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

    let rewrite = route.rewrites_json(&app);
    let body_bytes = body.collect().await?.to_bytes();

    // `!cinder …` command: handled here, never sent to Discord.
    if let Route::SendMessage { channel_id } = route {
        if let Some(resp) = run_command(&app, channel_id, &parts.headers, &body_bytes)? {
            return Ok(resp);
        }
    }
    // Messages you send or edit: links cleaned…
    let body_bytes = match route {
        Route::SendMessage { .. } | Route::EditMessage => outgoing::rewrite(&app, &parts.headers, body_bytes),
        _ => body_bytes,
    };

    // Attachments of deleted messages carry a marker: it is removed before
    // going to Discord, and the image is tinted red on the way back.
    let (upstream_query, deleted_attachment) = match route {
        Route::Attachment(_) => cdn_cache::strip_marker(query.as_deref()),
        _ => (query.clone(), false),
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

    match &route {
        Route::MessageList { channel_id } if rewrite && status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = message_logger::patch_message_list(&app, *channel_id, query.as_deref(), &bytes)
                .unwrap_or_else(|e| {
                    warn!("message logger (history): {e:#}");
                    None
                });
            bytes_response(status, &headers, patched.map(Bytes::from).unwrap_or(bytes))
        }
        Route::Profile { user_id } if rewrite && status.is_success() && !is_encoded(upstream.headers()) => {
            let headers = upstream.headers().clone();
            let bytes = upstream.bytes().await?;
            let patched = mutual_groups::patch_profile(&app, *user_id, &bytes).unwrap_or_else(|e| {
                warn!("mutual groups: {e:#}");
                None
            });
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
                if let Err(e) = app.attachments.store(key, ct, &bytes) {
                    debug!("attachment cache: {e}");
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
