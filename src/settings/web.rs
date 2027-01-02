//! The settings page, and the commands other cinder processes send.
//!
//! Served on cinder's proxy port (127.0.0.1 only) under `/__cinder/`. Every
//! call except the page itself needs the control token, which only cinder
//! knows: it puts it in the address it opens in the browser, and the page
//! sends it back in a header (so other websites cannot use the API, even
//! through the browser). The Host header is checked too, against DNS
//! rebinding.

use std::convert::Infallible;
use std::sync::Arc;

use anyhow::Result;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tracing::{info, warn};

use crate::config::{Config, ReleaseChannel};
use crate::http_hooks::{full, Body};
use crate::launcher::DiscordApp;
use crate::plugins::{commands, dm_groups};
use crate::settings::{self, history, Category, Mod};
use crate::state::App;
use crate::{install, launcher, update};

pub const PREFIX: &str = "/__cinder/";
pub const TOKEN_HEADER: &str = "x-cinder-token";
const PAGE: &str = include_str!("page.html");
/// The panel of the layer over Discord (see [`crate::overlay`]).
const OVERLAY_PAGE: &str = include_str!("../overlay/page.html");
/// The DM list of the layer (see [`dm_groups`]).
const DMS_PAGE: &str = include_str!("../overlay/dms.html");
/// Where that page may load pictures from: Discord's avatars.
const AVATARS: &str = "https://cdn.discordapp.com";
/// How long a question about the DM list waits for a change, and how often it looks.
const DMS_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
const DMS_LOOK: std::time::Duration = std::time::Duration::from_millis(250);
const MAX_BODY: usize = 256 * 1024;

/// Address of the settings page, token included.
pub fn page_url(app: &App) -> String {
    format!("http://127.0.0.1:{}{PREFIX}settings?t={}", app.cfg().proxy.port, app.control_token)
}

/// Opens the settings page in the default browser.
pub fn open_page(app: &App) {
    crate::util::open_url(&page_url(app));
}

/// Serves one connection (the request head may already have been read: `stream` replays it).
pub async fn serve<S>(stream: S, app: Arc<App>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |req| {
        let app = app.clone();
        async move {
            Ok::<_, Infallible>(route(req, &app).await.unwrap_or_else(|e| {
                warn!("settings page: {e:#}");
                text(StatusCode::INTERNAL_SERVER_ERROR, "cinder: error")
            }))
        }
    });
    http1::Builder::new().serve_connection(TokioIo::new(stream), service).await.ok();
}

fn host_allowed(headers: &HeaderMap, port: u16) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return false };
    // `cinder` is what other cinder processes send.
    host == "cinder" || host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

fn authorized(headers: &HeaderMap, app: &App) -> bool {
    headers.get(TOKEN_HEADER).and_then(|v| v.to_str().ok()) == Some(app.control_token.as_str())
}

async fn route(req: Request<Incoming>, app: &Arc<App>) -> Result<Response<Body>> {
    let path = req.uri().path().strip_prefix(PREFIX).unwrap_or_default().to_string();
    if !host_allowed(req.headers(), app.cfg().proxy.port) {
        return Ok(text(StatusCode::FORBIDDEN, "forbidden"));
    }
    if req.method() == Method::GET && path == "settings" {
        return Ok(page(page_html(), ""));
    }
    if req.method() == Method::GET && path == "overlay" {
        return Ok(page(OVERLAY_PAGE, ""));
    }
    if req.method() == Method::GET && path == "overlay-dms" {
        return Ok(page(DMS_PAGE, AVATARS));
    }
    if !authorized(req.headers(), app) {
        return Ok(text(StatusCode::FORBIDDEN, "forbidden"));
    }
    let method = req.method().clone();
    let query = req.uri().query().map(str::to_string);
    match (method, path.as_str()) {
        (Method::GET, "api/settings") => json_response(&state(app)?),
        (Method::PUT, "api/settings") => {
            let body = read_body(req).await?;
            let cfg: Config = match serde_json::from_slice(&body) {
                Ok(cfg) => cfg,
                Err(e) => return Ok(text(StatusCode::BAD_REQUEST, &format!("invalid settings: {e}"))),
            };
            settings::replace(app, cfg);
            info!("settings changed from the settings page");
            json_response(&state(app)?)
        }
        (Method::PUT, "api/autostart") => {
            #[derive(Deserialize)]
            struct Autostart {
                on: bool,
            }
            let body = read_body(req).await?;
            let Ok(Autostart { on }) = serde_json::from_slice(&body) else {
                return Ok(text(StatusCode::BAD_REQUEST, "invalid body"));
            };
            if let Err(e) = install::set_autostart(app.cfg().launcher.channel, on) {
                return Ok(text(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")));
            }
            app.cfg_version.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            json_response(&state(app)?)
        }
        (Method::GET, "api/discord-versions") => json_response(&discord_versions(app)),
        (Method::PUT, "api/discord-versions") => {
            #[derive(Deserialize)]
            struct Version {
                id: String,
                on: bool,
            }
            let body = read_body(req).await?;
            let Ok(Version { id, on }) = serde_json::from_slice(&body) else {
                return Ok(text(StatusCode::BAD_REQUEST, "invalid body"));
            };
            let Some(channel) = ReleaseChannel::ALL.into_iter().find(|c| c.arg() == id) else {
                return Ok(text(StatusCode::NOT_FOUND, "unknown Discord version"));
            };
            if channel == app.cfg().launcher.channel {
                return Ok(text(StatusCode::BAD_REQUEST, "this page belongs to it: use Uninstall in its tray menu"));
            }
            if on && launcher::channel_app(channel) != DiscordApp::Phoenix {
                return Ok(text(StatusCode::BAD_REQUEST, &format!("{} does not use Discord Phoenix", channel.label())));
            }
            let done = tokio::task::spawn_blocking(move || {
                if on {
                    install::add_channel(channel)
                } else {
                    install::remove_channel(channel)
                }
            })
            .await?;
            if let Err(e) = done {
                return Ok(text(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")));
            }
            info!("cinder {} for {} (settings page)", if on { "installed" } else { "removed" }, channel.label());
            json_response(&discord_versions(app))
        }
        (Method::PUT, "api/mod") => {
            #[derive(Deserialize)]
            struct Switch {
                id: String,
                on: bool,
            }
            let body = read_body(req).await?;
            let Ok(Switch { id, on }) = serde_json::from_slice(&body) else {
                return Ok(text(StatusCode::BAD_REQUEST, "invalid body"));
            };
            let Some(m) = Mod::find(&id) else {
                return Ok(text(StatusCode::NOT_FOUND, "unknown mod"));
            };
            settings::set_mod(app, m, on);
            info!("{} {} (settings page)", m.id(), if on { "on" } else { "off" });
            json_response(&state(app)?)
        }
        (Method::GET, "api/dms") => {
            let params = crate::util::query_params(query.as_deref());
            json_response(&dm_list(app, params.get("seen").map(String::as_str)).await)
        }
        (Method::POST, "api/dms/act") => {
            let body = read_body(req).await?;
            let Ok(what) = serde_json::from_slice::<dm_groups::ActOn>(&body) else {
                return Ok(text(StatusCode::BAD_REQUEST, "invalid body"));
            };
            match dm_groups::act(app, &what).await {
                Ok(()) => json_response(&json!({ "ok": true })),
                Err(e) => Ok(text(StatusCode::BAD_REQUEST, &format!("{e:#}"))),
            }
        }
        (Method::POST, "api/dm-groups") => {
            let body = read_body(req).await?;
            let Ok(edit) = serde_json::from_slice::<dm_groups::Edit>(&body) else {
                return Ok(text(StatusCode::BAD_REQUEST, "invalid body"));
            };
            match app.dm_groups.edit(&edit) {
                Ok(()) => json_response(&dm_list(app, None).await),
                Err(e) => Ok(text(StatusCode::BAD_REQUEST, &format!("{e:#}"))),
            }
        }
        (Method::GET, "api/message-history") => {
            let params = crate::util::query_params(query.as_deref());
            let id = params.get("id").and_then(|id| id.parse::<u64>().ok()).unwrap_or_default();
            json_response(&message_history(app, id)?)
        }
        (Method::GET, "api/history") => {
            let q = history::Query::from_params(&crate::util::query_params(query.as_deref()));
            json_response(&history::page(app, &q)?)
        }
        (Method::GET, "api/history/export") => {
            let params = crate::util::query_params(query.as_deref());
            let format = params.get("format").cloned().unwrap_or_else(|| "json".into());
            match history::export(app, &history::Query::from_params(&params), &format) {
                Ok((content_type, name, body)) => Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(full(body))?),
                Err(e) => Ok(text(StatusCode::BAD_REQUEST, &format!("{e:#}"))),
            }
        }
        (Method::POST, "api/forget-all") => {
            let n = commands::forget_all(app, None)?;
            json_response(&json!({ "forgotten": n }))
        }
        (Method::POST, "api/restart-discord") => {
            let app = app.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = launcher::ensure_running(&app, &[]) {
                    warn!("restarting Discord: {e:#}");
                }
            });
            json_response(&json!({ "ok": true }))
        }
        (Method::POST, "api/update/check") => {
            // The result (or the error) is in the update status.
            let _ = update::refresh(app, false).await;
            json_response(&state(app)?)
        }
        (Method::POST, "api/update/install") => {
            let app2 = app.clone();
            tokio::spawn(async move {
                if let Err(e) = update::install_now(&app2).await {
                    warn!("installing the update: {e:#}");
                }
            });
            json_response(&state(app)?)
        }
        (Method::POST, "api/safe-mode") => {
            #[derive(Deserialize)]
            struct Pause {
                on: bool,
            }
            let body = read_body(req).await?;
            let Ok(Pause { on }) = serde_json::from_slice(&body) else {
                return Ok(text(StatusCode::BAD_REQUEST, "invalid body"));
            };
            if on {
                app.safe.enter(app, "You paused the mods.", true);
            } else {
                app.safe.leave();
            }
            json_response(&state(app)?)
        }
        (Method::GET, "api/export") => Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/toml; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .body(full(app.cfg().file_text()?))?),
        (Method::POST, "api/import") => {
            let body = read_body(req).await?;
            match Config::from_exported(&String::from_utf8_lossy(&body)) {
                Ok(cfg) => {
                    settings::replace(app, cfg);
                    info!("settings imported from a file");
                    json_response(&state(app)?)
                }
                Err(e) => Ok(text(StatusCode::BAD_REQUEST, &format!("{e:#}"))),
            }
        }
        (Method::GET, "api/log") => json_response(&json!({ "lines": crate::journal::recent() })),
        (Method::GET, "api/report") => json_response(&json!({ "text": report(app) })),
        (Method::GET, "api/health") => json_response(&app.health.status(&app.cfg())),
        (Method::GET, "api/reminders") => json_response(&reminders_json(app)),
        (Method::POST, "api/reminders/cancel") => {
            let body = read_body(req).await?;
            let id = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["id"].as_str()?.parse::<u64>().ok());
            let Some(id) = id else { return Ok(text(StatusCode::BAD_REQUEST, "invalid body")) };
            app.reminders.cancel(id);
            json_response(&reminders_json(app))
        }
        (Method::POST, "api/update/rollback") => {
            let app2 = app.clone();
            tokio::spawn(async move {
                if let Err(e) = update::go_back(&app2).await {
                    warn!("going back to the earlier version: {e:#}");
                    app2.notify("cinder could not go back", &format!("{e:#}"));
                }
            });
            json_response(&state(app)?)
        }
        (Method::POST, "api/open-folder") => {
            let opener = if cfg!(windows) { "explorer" } else { "open" };
            let _ = std::process::Command::new(opener).arg(&app.paths.root).spawn();
            json_response(&json!({ "ok": true }))
        }
        (Method::GET, "launch" | "exit" | "quit") => {
            control(app, &path);
            Ok(text(StatusCode::OK, "ok"))
        }
        _ => Ok(text(StatusCode::NOT_FOUND, "not found")),
    }
}

/// Reminders still to show (ids as text: they are too big for JavaScript numbers).
fn reminders_json(app: &App) -> Value {
    let list: Vec<Value> = app
        .reminders
        .upcoming()
        .iter()
        .map(|r| json!({ "id": r.id.to_string(), "due": r.due, "author": r.author, "snippet": r.snippet, "link": r.link() }))
        .collect();
    json!({ "reminders": list })
}

/// What the page shows.
fn state(app: &App) -> Result<Value> {
    let cfg = app.cfg();
    let (deleted, edited) = app.store.counts()?;
    let mods: Vec<Value> = Mod::all()
        .map(|m| {
            let info = m.info();
            json!({
                "id": info.id,
                "name": info.name,
                "label": info.label,
                "description": info.description,
                "category": info.category,
                "warning": info.warning,
                "options": info.options,
                "on": m.is_on(&cfg),
            })
        })
        .collect();
    let categories: Vec<Value> =
        Category::ALL.iter().map(|c| json!({ "id": c.id(), "label": c.label(), "emoji": c.emoji() })).collect();
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "discord": cfg.launcher.channel.label(),
        "os": std::env::consts::OS,
        "autostart": install::autostart_enabled(cfg.launcher.channel),
        "stats": { "deleted": deleted, "edited": edited },
        "update": app.updates.status(),
        "safe_mode": app.safe.status(),
        "scopable": crate::settings::scopes::SCOPABLE,
        "mods": mods,
        "categories": categories,
        "settings": *cfg,
    }))
}

/// Every Discord version: whether it uses Phoenix, and whether cinder is
/// installed for it.
fn discord_versions(app: &App) -> Value {
    let here = app.cfg().launcher.channel;
    let installed = install::installed_channels();
    ReleaseChannel::ALL
        .iter()
        .map(|c| {
            let kind = match launcher::channel_app(*c) {
                DiscordApp::Phoenix => "phoenix",
                DiscordApp::OldApp => "old",
                DiscordApp::Missing => "missing",
            };
            json!({ "id": c.arg(), "label": c.label(), "app": kind, "installed": installed.contains(c), "here": *c == here })
        })
        .collect()
}

/// What a bug report needs: versions, safe mode, which mods are on, and the
/// recent log lines (which never contain messages or tokens).
fn report(app: &App) -> String {
    let cfg = app.cfg();
    let phoenix = launcher::discord_version(&cfg.launcher).unwrap_or_else(|| "not found".into());
    let safe = match app.safe.status() {
        Some(r) => format!("on since {} ({})", r.since, r.reason),
        None => "off".into(),
    };
    let on: Vec<&str> = Mod::all().filter(|m| m.is_on(&cfg)).map(|m| m.id()).collect();
    let mut text = format!(
        "cinder {} on {} ({})\nDiscord {} ({phoenix})\nSafe mode: {safe}\nMod crashes since start: {}\nMods on ({} of {}): {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        cfg.launcher.channel.label(),
        app.safe.crashes_seen(),
        on.len(),
        Mod::all().count(),
        on.join(", "),
    );
    text.push_str(&app.health.report(&cfg));
    text.push_str("\nRecent log:\n");
    let lines = crate::journal::recent();
    for line in &lines[lines.len().saturating_sub(200)..] {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// Commands sent by another cinder process.
fn control(app: &Arc<App>, command: &str) {
    match command {
        "launch" => {
            let app = app.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = launcher::ensure_running(&app, &[]) {
                    warn!("starting Discord Phoenix: {e:#}");
                }
            });
        }
        "exit" => {
            info!("asked to exit by another cinder process (update)");
            app.request_quit();
        }
        "quit" => {
            // Uninstall from another channel's instance: give Discord back
            // without cinder, then exit.
            info!("asked to quit by another cinder process (uninstall)");
            let app = app.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = launcher::restart_without_cinder(&app) {
                    warn!("restarting Discord: {e:#}");
                }
                std::process::exit(0);
            });
        }
        _ => {}
    }
}

async fn read_body(req: Request<Incoming>) -> Result<bytes::Bytes> {
    Ok(Limited::new(req.into_body(), MAX_BODY).collect().await.map_err(|e| anyhow::anyhow!("{e}"))?.to_bytes())
}

/// One of cinder's pages. `pictures`: where it may load pictures from, besides itself.
fn page(html: &'static str, pictures: &str) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(
            header::CONTENT_SECURITY_POLICY,
            format!(
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; \
                 img-src data: {pictures}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
            ),
        )
        .body(full(html))
        .expect("page response")
}

/// The DM list. With the `version` the page already shows, the answer waits for
/// a change (or for [`DMS_WAIT`]): the page follows messages and statuses at
/// once, without asking all the time.
async fn dm_list(app: &App, seen: Option<&str>) -> Value {
    let started = std::time::Instant::now();
    loop {
        let mut view = dm_groups::view(app);
        let version = sha1_smol::Sha1::from(view.to_string()).digest().to_string();
        if seen != Some(version.as_str()) || started.elapsed() >= DMS_WAIT {
            view["version"] = json!(version);
            return view;
        }
        tokio::time::sleep(DMS_LOOK).await;
    }
}

/// What cinder kept of a message, for the layer's panel: its last text, and
/// its earlier versions with when each was replaced.
fn message_history(app: &App, id: u64) -> Result<Value> {
    let Some(stored) = app.store.get(id)? else { return Ok(json!({ "found": false })) };
    let author = &stored.json["author"];
    let versions: Vec<Value> = app
        .store
        .history_times(id)?
        .into_iter()
        .map(|(content, replaced)| json!({ "content": content, "replaced": replaced }))
        .collect();
    Ok(json!({
        "found": true,
        "deleted": stored.deleted,
        "content": stored.content,
        "author": author["global_name"].as_str().or_else(|| author["username"].as_str()),
        "versions": versions,
    }))
}

/// The page, with cinder's logo in its header and as its icon.
fn page_html() -> &'static str {
    static HTML: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        const LOGO: &str = include_str!("../../assets/logo.svg");
        // As a data: URL (the page's rules allow data: pictures only).
        let url: String = LOGO
            .chars()
            .map(|c| match c {
                '"' => "'".to_string(),
                '#' => "%23".to_string(),
                '%' => "%25".to_string(),
                '<' => "%3C".to_string(),
                '>' => "%3E".to_string(),
                '\n' | '\r' => " ".to_string(),
                c => c.to_string(),
            })
            .collect();
        PAGE.replace("<!--logo-->", LOGO).replace("<!--logo-url-->", &url)
    });
    &HTML
}

fn json_response(value: &Value) -> Result<Response<Body>> {
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(full(serde_json::to_vec(value)?))?)
}

fn text(status: StatusCode, body: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(full(body.to_string()))
        .expect("text response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_shows_the_logo() {
        let html = page_html();
        assert!(!html.contains("<!--logo"), "every place of the logo is filled");
        assert!(html.contains("<div class=\"logo\" aria-hidden=\"true\"><svg"));
        assert!(html.contains("href=\"data:image/svg+xml,%3Csvg"));
        let icon = html.split("data:image/svg+xml,").nth(1).unwrap().split('"').next().unwrap();
        assert!(!icon.contains('#') && !icon.contains('<'), "the icon's URL is encoded");
    }

    #[test]
    fn only_local_hosts_are_allowed() {
        let mut h = HeaderMap::new();
        assert!(!host_allowed(&h, 47815));
        for (host, ok) in [
            ("127.0.0.1:47815", true),
            ("localhost:47815", true),
            ("cinder", true),
            ("127.0.0.1:1234", false),
            ("evil.example:47815", false),
        ] {
            h.insert(header::HOST, host.parse().unwrap());
            assert_eq!(host_allowed(&h, 47815), ok, "{host}");
        }
    }

    #[test]
    fn api_needs_the_token() {
        let app = App::for_tests();
        let mut h = HeaderMap::new();
        assert!(!authorized(&h, &app));
        h.insert(TOKEN_HEADER, "wrong".parse().unwrap());
        assert!(!authorized(&h, &app));
        h.insert(TOKEN_HEADER, app.control_token.parse().unwrap());
        assert!(authorized(&h, &app));
    }

    #[test]
    fn report_has_versions_but_no_personal_settings() {
        let app = App::for_tests();
        app.update_cfg(|c| c.tags.tags = vec!["secret: do not leak".into()]);
        let r = report(&app);
        assert!(r.contains(env!("CARGO_PKG_VERSION")));
        assert!(r.contains("Safe mode: off"));
        assert!(!r.contains("do not leak"));
        app.safe.enter(&app, "Testing.", true);
        assert!(report(&app).contains("Safe mode: on"));
        assert!(state(&app).unwrap()["safe_mode"]["manual"].as_bool().unwrap());
    }

    #[test]
    fn state_lists_every_mod_and_the_settings() {
        let app = App::for_tests();
        let s = state(&app).unwrap();
        assert_eq!(s["mods"].as_array().unwrap().len(), Mod::all().count());
        assert!(s["settings"]["message_logger"]["enabled"].is_boolean());
        let back: Config = serde_json::from_value(s["settings"].clone()).unwrap();
        assert_eq!(back.proxy.port, app.cfg().proxy.port);
    }
}
