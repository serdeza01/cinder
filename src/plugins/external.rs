//! Mods that use a service outside Discord (all off by default, each one
//! warned about in the settings):
//!
//! - DeArrow: YouTube embeds get the crowd-sourced, less sensational title
//!   and thumbnail (sponsor.ajay.app);
//! - USRBG: profiles without a banner get the one their owner uploaded to
//!   USRBG (cinder serves the picture in place of Discord's CDN);
//! - ReviewDB: profiles show the latest reviews people left (read only).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::Bytes;
use regex::Regex;
use serde_json::{json, Value};
use tracing::debug;

use crate::state::App;
use crate::util::one_line;

/// Fake banner hashes start with this (hex, so it looks like a real one).
const BANNER_MARK: &str = "c1db6000";
const USRBG_DB: &str = "https://usrbg.is-hardly.online/users";
const USRBG_REFRESH: Duration = Duration::from_secs(6 * 3600);

fn client() -> reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(Duration::from_secs(8))
            .user_agent(concat!("cinder/", env!("CARGO_PKG_VERSION"), " (+https://github.com/serdeza01/cinder)"))
            .build()
            .unwrap_or_default()
    });
    CLIENT.clone()
}

async fn get_json(url: &str) -> Result<Value> {
    let resp = client().get(url).send().await?.error_for_status()?;
    Ok(serde_json::from_slice(&resp.bytes().await?)?)
}

// ---- DeArrow ----

static YOUTUBE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:youtube\.com/(?:watch\?(?:.*&)?v=|shorts/|embed/)|youtu\.be/)([A-Za-z0-9_-]{11})").unwrap()
});

/// A title and a thumbnail time.
type Branding = (Option<String>, Option<f64>);

/// Branding per video, None when DeArrow has nothing.
static BRANDING: LazyLock<Mutex<HashMap<String, Option<Branding>>>> = LazyLock::new(Default::default);

async fn branding(video: &str) -> Option<Branding> {
    if let Some(known) = BRANDING.lock().unwrap().get(video).cloned() {
        return known;
    }
    let found = async {
        let v = get_json(&format!("https://sponsor.ajay.app/api/branding?videoID={video}")).await.ok()?;
        let title = v["titles"]
            .as_array()?
            .iter()
            .find(|t| t["original"] != true && (t["locked"] == true || t["votes"].as_i64().unwrap_or(0) >= 0))
            .and_then(|t| t["title"].as_str())
            .map(|t| t.replace('>', "").trim().to_string());
        let thumb = v["thumbnails"]
            .as_array()
            .and_then(|list| list.iter().find(|t| t["original"] != true))
            .and_then(|t| t["timestamp"].as_f64());
        (title.is_some() || thumb.is_some()).then_some((title, thumb))
    }
    .await;
    let mut cache = BRANDING.lock().unwrap();
    if cache.len() > 1000 {
        cache.clear();
    }
    cache.insert(video.to_string(), found.clone());
    found
}

/// Applies known DeArrow brandings to the YouTube embeds of a message.
/// Returns the ids of videos still unknown.
fn apply_branding(msg: &mut Value) -> (bool, Vec<String>) {
    let mut changed = false;
    let mut unknown = Vec::new();
    for embed in msg.get_mut("embeds").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(url) = embed["url"].as_str() else { continue };
        let Some(video) = YOUTUBE_ID.captures(url).map(|c| c[1].to_string()) else { continue };
        let known = BRANDING.lock().unwrap().get(&video).cloned();
        match known {
            Some(Some((title, thumb))) => {
                if let Some(title) = title.filter(|t| embed["title"].as_str() != Some(t.as_str())) {
                    embed["title"] = json!(title);
                    changed = true;
                }
                if let Some(time) = thumb {
                    let url = format!("https://dearrow-thumb.ajay.app/api/v1/getThumbnail?videoID={video}&time={time}");
                    if embed["thumbnail"]["url"].as_str() != Some(url.as_str()) && embed["thumbnail"].is_object() {
                        embed["thumbnail"]["url"] = json!(url);
                        embed["thumbnail"]["proxy_url"] = json!(url);
                        changed = true;
                    }
                }
            }
            Some(None) => {}
            None => unknown.push(video),
        }
    }
    (changed, unknown)
}

/// A message with YouTube embeds: known brandings now, the others once
/// DeArrow answered (the message is then sent again to Phoenix).
pub fn dearrow(app: &Arc<App>, msg: &mut Value) -> bool {
    let here = crate::settings::scopes::config_here(
        app,
        crate::util::snowflake(&msg["channel_id"]),
        crate::util::snowflake(&msg["guild_id"]),
    );
    if !here.mods.dearrow || !msg["embeds"].as_array().is_some_and(|e| !e.is_empty()) {
        return false;
    }
    let (changed, unknown) = apply_branding(msg);
    if !unknown.is_empty() {
        let app = app.clone();
        let mut later = msg.clone();
        tokio::spawn(async move {
            let mut any = false;
            for video in unknown.iter().take(3) {
                any |= branding(video).await.is_some();
            }
            if any && apply_branding(&mut later).0 {
                app.inject("MESSAGE_UPDATE", later);
                app.health.acted("dearrow");
            }
        });
    }
    if changed {
        app.health.acted("dearrow");
    }
    changed
}

// ---- USRBG ----

struct Usrbg {
    fetched: Option<Instant>,
    /// user id → URL of their banner.
    banners: HashMap<u64, String>,
}

static USRBG: LazyLock<Mutex<Usrbg>> = LazyLock::new(|| Mutex::new(Usrbg { fetched: None, banners: HashMap::new() }));

/// After a crash (safe mode): a lock the crashed code held works again.
pub fn clear_poison() {
    BRANDING.clear_poison();
    USRBG.clear_poison();
}

async fn usrbg_banner(user: u64) -> Option<String> {
    let stale = USRBG.lock().unwrap().fetched.is_none_or(|t| t.elapsed() > USRBG_REFRESH);
    if stale {
        match get_json(USRBG_DB).await {
            Ok(db) => {
                let (endpoint, bucket, prefix) = (
                    db["endpoint"].as_str().unwrap_or(""),
                    db["bucket"].as_str().unwrap_or(""),
                    db["prefix"].as_str().unwrap_or(""),
                );
                let banners = db["users"]
                    .as_object()
                    .map(|users| {
                        users
                            .iter()
                            .filter_map(|(id, etag)| {
                                Some((id.parse().ok()?, format!("{endpoint}/{bucket}/{prefix}{id}?{}", etag.as_str()?)))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                *USRBG.lock().unwrap() = Usrbg { fetched: Some(Instant::now()), banners };
            }
            Err(e) => {
                debug!("USRBG: {e:#}");
                USRBG.lock().unwrap().fetched = Some(Instant::now());
            }
        }
    }
    USRBG.lock().unwrap().banners.get(&user).cloned()
}

/// Is this CDN path a banner cinder made up (USRBG)? Returns the user id.
pub fn usrbg_path(path: &str) -> Option<u64> {
    let rest = path.strip_prefix("/banners/")?;
    let (user, file) = rest.split_once('/')?;
    file.starts_with(BANNER_MARK).then(|| user.parse().ok()).flatten()
}

/// The USRBG banner picture of a user, served in place of Discord's CDN.
pub async fn usrbg_picture(user: u64) -> Result<(String, Bytes)> {
    let url = usrbg_banner(user).await.context("no USRBG banner")?;
    let resp = client().get(url).send().await?.error_for_status()?;
    let ct =
        resp.headers().get(http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("image/png").to_string();
    Ok((ct, resp.bytes().await?))
}

// ---- ReviewDB ----

/// How many ReviewDB reviews someone has, and a few of them as quotes.
pub async fn reviews(user: u64) -> Option<(u64, Vec<String>)> {
    let v = get_json(&format!("https://manti.vendicated.dev/api/reviewdb/users/{user}/reviews")).await.ok()?;
    let count = v["reviewCount"].as_u64().unwrap_or(0);
    let lines: Vec<String> = v["reviews"]
        .as_array()?
        .iter()
        .filter(|r| r["type"].as_u64() != Some(3) && r["sender"]["username"] != "ReviewDB")
        .take(3)
        .map(|r| {
            let who = r["sender"]["username"].as_str().unwrap_or("someone");
            format!("> “{}” · {who}", one_line(r["comment"].as_str().unwrap_or(""), 90))
        })
        .collect();
    Some((count, lines))
}

// ---- ReviewDB: writing reviews ----

const REVIEWDB_API: &str = "https://manti.vendicated.dev/api/reviewdb";
/// ReviewDB's Discord app, and where Discord sends its authorization (as in
/// Vencord's ReviewDB plugin).
const REVIEWDB_CLIENT_ID: &str = "915703782174752809";
const REVIEWDB_REDIRECT: &str = "https://manti.vendicated.dev/api/reviewdb/auth";
/// ReviewDB's token, kept apart from the settings (never in exports or on
/// the settings page) and only ever sent to ReviewDB.
const REVIEWDB_TOKEN_FILE: &str = "reviewdb-token.txt";

pub fn reviewdb_token(app: &App) -> Option<String> {
    let token = std::fs::read_to_string(app.paths.root.join(REVIEWDB_TOKEN_FILE)).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

pub fn forget_reviewdb_token(app: &App) {
    let _ = std::fs::remove_file(app.paths.root.join(REVIEWDB_TOKEN_FILE));
}

/// Connects cinder to ReviewDB to write reviews: Discord authorizes
/// ReviewDB's app on your account (scope "identify" only), then ReviewDB
/// gives a token for it.
pub async fn connect_reviewdb(app: &App) -> Result<()> {
    let path = format!(
        "/oauth2/authorize?client_id={REVIEWDB_CLIENT_ID}&response_type=code&redirect_uri={}&scope=identify",
        crate::util::url_encode(REVIEWDB_REDIRECT)
    );
    let body = json!({ "permissions": "0", "authorize": true, "integration_type": 0 });
    let answer = crate::discord_api::call(app, http::Method::POST, &path, Some(&body)).await?;
    let location = answer["location"].as_str().context("Discord did not authorize ReviewDB")?;
    if !location.starts_with(REVIEWDB_REDIRECT) {
        anyhow::bail!("unexpected answer from Discord");
    }
    let separator = if location.contains('?') { '&' } else { '?' };
    let resp = client()
        .get(format!("{location}{separator}clientMod=cinder"))
        .header(http::header::ACCEPT, "application/json")
        .send()
        .await
        .context("cannot reach ReviewDB")?;
    let ok = resp.status().is_success();
    let v: Value = serde_json::from_slice(&resp.bytes().await?).unwrap_or_default();
    if !ok {
        anyhow::bail!("ReviewDB refused: {}", v["message"].as_str().unwrap_or("no reason given"));
    }
    let token = v["token"].as_str().filter(|t| !t.is_empty()).context("ReviewDB sent no token")?;
    std::fs::write(app.paths.root.join(REVIEWDB_TOKEN_FILE), token)?;
    tracing::info!("connected to ReviewDB");
    Ok(())
}

/// Writes (or replaces) your review of a user. Returns ReviewDB's answer.
pub async fn add_review(app: &App, user: u64, comment: &str) -> Result<String> {
    let token = reviewdb_token(app).context("cinder is not connected to ReviewDB")?;
    let resp = client()
        .put(format!("{REVIEWDB_API}/users/{user}/reviews"))
        .header(http::header::ACCEPT, "application/json")
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::AUTHORIZATION, token)
        .body(serde_json::to_vec(&json!({ "userid": user.to_string(), "comment": comment }))?)
        .send()
        .await
        .context("cannot reach ReviewDB")?;
    let status = resp.status();
    let v: Value = serde_json::from_slice(&resp.bytes().await?).unwrap_or_default();
    let message = v["message"].as_str().unwrap_or_default().to_string();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        forget_reviewdb_token(app);
        anyhow::bail!("ReviewDB no longer accepts cinder's connection: connect again");
    }
    if !status.is_success() {
        anyhow::bail!("ReviewDB refused ({status}): {message}");
    }
    Ok(if message.is_empty() { "Review posted.".into() } else { message })
}
/// Does any of these mods change profiles?
pub fn changes_profiles(app: &App) -> bool {
    let m = &app.cfg().mods;
    m.usrbg || m.review_db
}

/// USRBG banner and ReviewDB reviews in a profile.
pub async fn patch_profile(app: &App, user_id: u64, body: &[u8]) -> Option<Vec<u8>> {
    let cfg = app.cfg();
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let mut changed = false;
    if cfg.mods.usrbg && v["user"]["banner"].is_null() && v["user_profile"]["banner"].is_null() {
        if let Ok(Some(url)) = tokio::time::timeout(Duration::from_secs(2), usrbg_banner(user_id)).await {
            let mut h = sha1_smol::Sha1::new();
            h.update(url.as_bytes());
            let hash = format!("{BANNER_MARK}{}", &h.digest().to_string()[..24]);
            v["user"]["banner"] = json!(hash);
            if v["user_profile"].is_object() {
                v["user_profile"]["banner"] = json!(hash);
            }
            changed = true;
            app.health.acted("usrbg");
        }
    }
    if cfg.mods.review_db {
        if let Ok(Some((count, lines))) = tokio::time::timeout(Duration::from_secs(2), reviews(user_id)).await {
            if count > 0 && !lines.is_empty() {
                let block = format!("-# ⭐ ReviewDB: {count} review(s)\n{}", lines.join("\n"));
                app.health.acted("reviewdb");
                changed |= crate::plugins::mutual_groups::append_bio(v.get_mut("user_profile"), &block);
            }
        }
    }
    changed.then(|| serde_json::to_vec(&v).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_youtube_videos() {
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?si=x",
            "https://youtube.com/shorts/dQw4w9WgXcQ",
        ] {
            assert_eq!(&YOUTUBE_ID.captures(url).unwrap()[1], "dQw4w9WgXcQ", "{url}");
        }
    }

    #[test]
    fn applies_known_brandings() {
        BRANDING.lock().unwrap().insert("aaaaaaaaaaa".into(), Some((Some("Calm title".into()), Some(12.5))));
        let mut msg = json!({ "embeds": [{ "url": "https://youtu.be/aaaaaaaaaaa", "title": "YOU WON'T BELIEVE", "thumbnail": { "url": "x" } },
                                        { "url": "https://youtu.be/bbbbbbbbbbb", "title": "Other" }] });
        let (changed, unknown) = apply_branding(&mut msg);
        assert!(changed);
        assert_eq!(msg["embeds"][0]["title"], "Calm title");
        assert!(msg["embeds"][0]["thumbnail"]["url"].as_str().unwrap().contains("time=12.5"));
        assert_eq!(unknown, vec!["bbbbbbbbbbb".to_string()]);
    }

    #[test]
    fn recognises_made_up_banners() {
        assert_eq!(usrbg_path(&format!("/banners/42/{BANNER_MARK}0123456789abcdef01234567.png")), Some(42));
        assert_eq!(usrbg_path("/banners/42/a_0123.png"), None);
    }
}
