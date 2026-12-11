//! Updates.
//!
//! cinder asks GitHub for the latest release of serdeza01/cinder a few seconds
//! after it starts, then every 6 hours, and says when a new version is out
//! (a notification once per version, the tray menu, the settings page and
//! `!cinder version`). On Windows it also installs it:
//!
//! 1. the new `cinder.exe` is downloaded next to the installed one, as
//!    `cinder-<version>.exe`. It is kept only if it matches the SHA-256
//!    published with the release and answers `--version` with the expected
//!    version (so a build that Windows refuses to run is never installed);
//! 2. it replaces the installed executable when Discord is closed, when cinder
//!    starts (usually at login, before Discord), or right away from the menu,
//!    the settings page or `!cinder update`. The running executable is renamed
//!    `cinder.old.exe` (Windows allows that, not overwriting it), the new one
//!    takes its place, and every cinder using it restarts in the background.
//!    Discord keeps running and reconnects by itself within a second.
//!
//! On macOS the menu opens the release page instead.

// Installing is Windows only: on macOS part of this module is only used by tests.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use tracing::{info, warn};

use crate::state::App;

/// Where every version is published.
pub const RELEASES_PAGE: &str = "https://github.com/serdeza01/cinder/releases";
const LATEST_API: &str = "https://api.github.com/repos/serdeza01/cinder/releases/latest";
const RELEASES_API: &str = "https://api.github.com/repos/serdeza01/cinder/releases?per_page=15";
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// How often cinder looks whether Discord was closed, to install a downloaded update.
const TICK: Duration = Duration::from_secs(5 * 60);
const MAX_EXE_SIZE: u64 = 200 * 1024 * 1024;
const MAX_SUMS_SIZE: usize = 64 * 1024;
const SUMS_ASSET: &str = "SHA256SUMS.txt";

/// Release asset with this platform's executable (only Windows installs updates).
fn exe_asset() -> Option<&'static str> {
    if cfg!(windows) {
        Some("cinder.exe")
    } else {
        None
    }
}

/// A version: `major.minor.patch`, or a pre-release of it (`-alpha.N`,
/// `-beta.N`, `-rc.N`), which comes before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64, Pre);

/// Pre-release stage, in the order they come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pre {
    Alpha(u64),
    Beta(u64),
    Rc(u64),
    Release,
}

impl Version {
    /// A release (not a pre-release).
    #[cfg(test)]
    pub const fn release(major: u64, minor: u64, patch: u64) -> Self {
        Version(major, minor, patch, Pre::Release)
    }

    /// Reads `1.2.3`, `v1.2.3` or `1.2.3-beta.4`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let (major, minor, patch) =
            (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Pre::Release,
            Some(pre) => {
                let (stage, n) = pre.split_once('.')?;
                let n = n.parse().ok()?;
                match stage {
                    "alpha" => Pre::Alpha(n),
                    "beta" => Pre::Beta(n),
                    "rc" => Pre::Rc(n),
                    _ => return None,
                }
            }
        };
        Some(Version(major, minor, patch, pre))
    }

    pub fn is_prerelease(&self) -> bool {
        self.3 != Pre::Release
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the crate version is major.minor.patch[-stage.n]")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)?;
        match self.3 {
            Pre::Alpha(n) => write!(f, "-alpha.{n}"),
            Pre::Beta(n) => write!(f, "-beta.{n}"),
            Pre::Rc(n) => write!(f, "-rc.{n}"),
            Pre::Release => Ok(()),
        }
    }
}

/// The latest release, as GitHub describes it.
#[derive(Debug, Clone)]
pub struct Release {
    pub version: Version,
    /// Release page (what's new).
    pub page: String,
    /// Download address and size of this platform's executable.
    exe: Option<(String, u64)>,
    /// Download address of the checksums.
    sums: Option<String>,
}

/// A release from GitHub's answer. Pre-releases only with `beta`.
fn parse_release(v: &Value, beta: bool) -> Option<Release> {
    if v["draft"].as_bool() == Some(true) || (!beta && v["prerelease"].as_bool() == Some(true)) {
        return None;
    }
    let version = Version::parse(v["tag_name"].as_str()?)?;
    if !beta && version.is_prerelease() {
        return None;
    }
    let page = v["html_url"]
        .as_str()
        .filter(|url| url.starts_with("https://github.com/serdeza01/cinder/"))
        .unwrap_or(RELEASES_PAGE)
        .to_string();
    let assets = v["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
    let find = |name: &str| assets.iter().find(|a| a["name"].as_str() == Some(name));
    let exe = exe_asset()
        .and_then(find)
        .and_then(|a| Some((a["browser_download_url"].as_str()?.to_string(), a["size"].as_u64()?)));
    let sums = find(SUMS_ASSET).and_then(|a| a["browser_download_url"].as_str()).map(String::from);
    Some(Release { version, page, exe, sums })
}

/// The SHA-256 that `SHA256SUMS.txt` gives for `name` (lowercase hex).
fn expected_sha256(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let hash = words.next()?;
        let file = words.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    /// Downloaded and checked: installs at the next good moment.
    Ready,
    Installing,
}

/// What cinder knows about updates (shown by the menu and the settings page).
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub phase: Phase,
    /// Newest version published, once known.
    pub latest: Option<String>,
    /// Is `latest` newer than this cinder?
    pub available: bool,
    /// Release page of `latest` (or the list of releases).
    pub page: String,
    /// Last successful check, in seconds since 1970.
    pub checked_at: Option<u64>,
    pub error: Option<String>,
    /// Does this cinder install updates by itself (Windows, installed copy)?
    pub can_install: bool,
    /// Version kept from before the last update, that cinder can go back to.
    pub previous: Option<String>,
}

pub struct Updater {
    status: Mutex<Status>,
    release: Mutex<Option<Release>>,
    /// Bumped at each change, so that the tray menu can follow.
    pub changes: AtomicU64,
    /// One check, download or install at a time.
    busy: tokio::sync::Mutex<()>,
}

impl Updater {
    pub fn new() -> Self {
        Self {
            status: Mutex::new(Status {
                phase: Phase::Idle,
                latest: None,
                available: false,
                page: RELEASES_PAGE.to_string(),
                checked_at: None,
                error: None,
                can_install: can_install(),
                previous: None,
            }),
            release: Mutex::new(None),
            changes: AtomicU64::new(0),
            busy: tokio::sync::Mutex::new(()),
        }
    }

    pub fn status(&self) -> Status {
        let mut status = self.status.lock().unwrap().clone();
        if status.can_install {
            status.previous = previous_version().map(|v| v.to_string());
        }
        status
    }

    fn set(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap());
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// The latest release, if it is newer than this cinder.
    fn newer(&self) -> Option<Release> {
        self.release.lock().unwrap().clone().filter(|r| r.version > Version::current())
    }

    /// Idle, or Ready when the newer version is already downloaded.
    fn settle(&self) {
        let ready = self.newer().is_some_and(|r| staged_exe(r.version).is_some_and(|p| p.exists()));
        self.set(|s| s.phase = if ready { Phase::Ready } else { Phase::Idle });
    }
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

/// This cinder replaces itself on update: Windows, running the installed copy.
pub fn can_install() -> bool {
    cfg!(windows)
        && matches!(
            (std::env::current_exe(), crate::install::installed_exe()),
            (Ok(current), Ok(installed)) if crate::install::same_file(&current, &installed)
        )
}

fn install_dir() -> Option<PathBuf> {
    crate::install::installed_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Where a downloaded version waits to be installed.
fn staged_exe(version: Version) -> Option<PathBuf> {
    Some(install_dir()?.join(format!("cinder-{version}.exe")))
}

/// The newest downloaded version waiting in `dir`, if newer than this cinder.
fn find_staged(dir: &Path) -> Option<(Version, PathBuf)> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = Version::parse(name.strip_prefix("cinder-")?.strip_suffix(".exe")?)?;
            Some((version, entry.path()))
        })
        .filter(|(v, _)| *v > Version::current())
        .max_by_key(|(v, _)| *v)
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("cinder/", env!("CARGO_PKG_VERSION"), " (update check)"))
        .use_rustls_tls()
        // Tests serve a fake release over plain HTTP; real releases are HTTPS only.
        .https_only(!cfg!(debug_assertions))
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()?)
}

/// The latest release, or with `beta` the recent releases (pre-releases
/// included: GitHub's "latest" never is one).
fn releases_url(beta: bool) -> String {
    // Debug builds can be pointed at a fake release (tests).
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("CINDER_UPDATE_URL") {
        return url;
    }
    if beta {
        RELEASES_API.to_string()
    } else {
        LATEST_API.to_string()
    }
}

/// The newest release in GitHub's answer: one release, or a list of them.
fn newest_release(value: &Value, beta: bool) -> Option<Release> {
    match value {
        Value::Array(list) => list.iter().filter_map(|r| parse_release(r, beta)).max_by_key(|r| r.version),
        one => parse_release(one, beta),
    }
}

async fn fetch_latest(beta: bool) -> Result<Release> {
    let res = client()?
        .get(releases_url(beta))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .context("cannot reach GitHub")?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        bail!("no release published yet");
    }
    let body = res.error_for_status().context("GitHub refused the check")?.bytes().await?;
    let value: Value = serde_json::from_slice(&body).context("unexpected answer from GitHub")?;
    newest_release(&value, beta).context("unexpected answer from GitHub")
}

/// Asks GitHub for the latest release. Returns it if it is newer than this cinder.
async fn check(app: &App) -> Result<Option<Release>> {
    let u = &app.updates;
    u.set(|s| {
        s.phase = Phase::Checking;
        s.error = None;
    });
    match fetch_latest(app.cfg().updates.beta).await {
        Ok(release) => {
            let available = release.version > Version::current();
            u.set(|s| {
                s.latest = Some(release.version.to_string());
                s.available = available;
                s.page = release.page.clone();
                s.checked_at = Some(now_secs());
            });
            *u.release.lock().unwrap() = Some(release);
            u.settle();
            Ok(u.newer())
        }
        Err(e) => {
            u.set(|s| s.error = Some(format!("{e:#}")));
            u.settle();
            Err(e)
        }
    }
}

/// Downloads a release next to the installed cinder and checks it. Returns
/// the file to install.
async fn download(app: &App, release: &Release) -> Result<PathBuf> {
    use tokio::io::AsyncWriteExt;

    let staged = staged_exe(release.version).context("cinder is not installed")?;
    if staged.exists() {
        return Ok(staged);
    }
    let (url, size) = release.exe.clone().context("this release has no executable for this computer")?;
    let sums_url = release.sums.clone().context("this release has no checksums")?;
    if size > MAX_EXE_SIZE {
        bail!("the download is too big ({size} bytes)");
    }
    app.updates.set(|s| {
        s.phase = Phase::Downloading;
        s.error = None;
    });
    let client = client()?;
    let sums = client.get(&sums_url).send().await?.error_for_status()?.bytes().await?;
    if sums.len() > MAX_SUMS_SIZE {
        bail!("the checksum file is too big");
    }
    let asset = exe_asset().context("no executable for this computer")?;
    let expected = expected_sha256(&String::from_utf8_lossy(&sums), asset)
        .with_context(|| format!("the checksums do not list {asset}"))?;

    // Not named like a version waiting to be installed until it is checked.
    let part = staged.with_file_name(format!("cinder-{}-download-{}.exe", release.version, std::process::id()));
    let result = async {
        let mut res = client.get(&url).send().await?.error_for_status()?;
        let mut file = tokio::fs::File::create(&part).await?;
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let mut total = 0u64;
        while let Some(chunk) = res.chunk().await? {
            total += chunk.len() as u64;
            if total > size {
                bail!("the download is bigger than announced");
            }
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.sync_all().await?;
        drop(file);
        if total != size || hex(hash.finish().as_ref()) != expected {
            bail!("the download does not match the published checksum");
        }
        check_runs(&part, release.version).await
    }
    .await;
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    if let Err(e) = tokio::fs::rename(&part, &staged).await {
        let _ = tokio::fs::remove_file(&part).await;
        if !staged.exists() {
            return Err(e.into());
        }
    }
    info!("cinder {} downloaded and checked", release.version);
    Ok(staged)
}

/// Starts the new executable with `--version`: it must run, and be the expected version.
async fn check_runs(exe: &Path, version: Version) -> Result<()> {
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("--version").stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .context("the new version did not answer")?
        .context("Windows refused to start the new version")?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !text.split_whitespace().any(|w| w == version.to_string()) {
        bail!("the new version did not start correctly");
    }
    Ok(())
}

/// Takes `update.lock` in the install folder, so that two cinder instances
/// never install at the same time. Released when dropped.
struct Lock(PathBuf);

impl Lock {
    fn take(dir: &Path) -> Option<Self> {
        let path = dir.join("update.lock");
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Some(Lock(path)),
                Err(_) => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .map(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(120))
                        .unwrap_or(true);
                    if !stale {
                        return None;
                    }
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        None
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Puts `staged` in place of `installed`. The running executable cannot be
/// overwritten but can be renamed: it is kept as `cinder.old.exe` until the
/// next start.
fn swap(installed: &Path, staged: &Path) -> Result<()> {
    let dir = installed.parent().context("install folder")?;
    let mut old = dir.join("cinder.old.exe");
    if old.exists() && std::fs::remove_file(&old).is_err() {
        // Still running (a cinder that did not exit yet).
        old = dir.join(format!("cinder.old-{}.exe", std::process::id()));
    }
    std::fs::rename(installed, &old).with_context(|| format!("moving {}", installed.display()))?;
    if let Err(e) = std::fs::rename(staged, installed) {
        let _ = std::fs::rename(&old, installed);
        return Err(e).context("putting the new version in place");
    }
    Ok(())
}

/// The version replaced by the last update, kept to go back to it.
const PREVIOUS_EXE: &str = "cinder-previous.exe";
/// Which version `cinder-previous.exe` is.
const PREVIOUS_FILE: &str = "previous-version.txt";

/// The kept earlier version in `dir`, if it is older than this cinder.
fn previous_in(dir: &Path) -> Option<Version> {
    if !dir.join(PREVIOUS_EXE).exists() {
        return None;
    }
    let version = Version::parse(&std::fs::read_to_string(dir.join(PREVIOUS_FILE)).ok()?)?;
    (version < Version::current()).then_some(version)
}

/// The earlier version cinder can go back to, if one is kept.
pub fn previous_version() -> Option<Version> {
    previous_in(&install_dir()?)
}

/// Right after an update: keeps the replaced executable (`cinder.old.exe`)
/// as `cinder-previous.exe`, instead of deleting it.
fn keep_previous(dir: &Path, from: Version) {
    let old = dir.join("cinder.old.exe");
    if !old.exists() {
        return;
    }
    let previous = dir.join(PREVIOUS_EXE);
    let _ = std::fs::remove_file(&previous);
    if std::fs::rename(&old, &previous).is_ok() {
        let _ = std::fs::write(dir.join(PREVIOUS_FILE), from.to_string());
        info!("cinder {from} kept, to go back to it if needed");
    }
}

/// Written next to the executable by an update, read by the new version
/// (which then says it was updated).
const UPDATED_FILE: &str = "updated.json";

/// How the process that installs an update goes on.
pub enum Handover {
    /// cinder is running: it restarts in the background, Discord untouched.
    Running,
    /// cinder is starting: the new version starts with these arguments instead.
    Starting(Vec<String>),
}

/// Installs a downloaded version: puts it in place, stops every cinder using
/// the installed executable and starts them again with the new version.
#[cfg(windows)]
fn apply(
    me: crate::config::ReleaseChannel,
    my_port: u16,
    staged: &Path,
    version: Version,
    how: Handover,
    say_updated: bool,
) -> Result<()> {
    use crate::config::{Config, Paths, ReleaseChannel};
    use crate::{install, proxy};

    let installed = install::installed_exe()?;
    let dir = installed.parent().context("install folder")?;
    let _lock = Lock::take(dir).context("another cinder is already installing the update")?;
    if !staged.exists() {
        bail!("this update was already installed");
    }

    // The other channels (PTB, Canary) using the same executable.
    struct Other {
        channel: ReleaseChannel,
        port: u16,
        token: Option<String>,
    }
    let control_token =
        |paths: &Paths| std::fs::read_to_string(paths.root.join("control.token")).ok().map(|t| t.trim().to_string());
    let my_token = Paths::resolve(me).ok().and_then(|paths| control_token(&paths));
    let mut channels = vec![me];
    let mut others = Vec::new();
    for channel in sharing_channels().into_iter().filter(|c| *c != me) {
        let Ok(paths) = Paths::resolve(channel) else { continue };
        let Ok(cfg) = Config::load_or_create(&paths.config, channel) else { continue };
        channels.push(channel);
        others.push(Other { channel, port: cfg.proxy.port, token: control_token(&paths) });
    }

    swap(&installed, staged)?;
    install::record_version(&channels, &version.to_string());
    if say_updated {
        let note = serde_json::json!({ "version": version.to_string(), "from": env!("CARGO_PKG_VERSION") });
        let _ = std::fs::write(dir.join(UPDATED_FILE), note.to_string());
    }

    let start = |args: Vec<String>| {
        if let Err(e) = std::process::Command::new(&installed).args(&args).spawn() {
            warn!("starting the new version ({}): {e}", args.join(" "));
        }
    };
    for other in &others {
        if other.token.as_deref().is_some_and(|token| proxy::send_control(other.port, token, "exit")) {
            start(install::resume_args(other.channel));
        }
    }
    match how {
        Handover::Running => start(install::resume_args(me)),
        Handover::Starting(mut args) => {
            // An older cinder may still run for this channel (it is told to
            // exit); the new one waits for the port.
            if let Some(token) = my_token {
                proxy::send_control(my_port, &token, "exit");
            }
            args.push("--wait-port".into());
            start(args);
        }
    }
    info!("cinder {version} installed, restarting");
    Ok(())
}

/// When cinder starts: installs a version downloaded earlier, if automatic
/// updates are on. Returns `true` when the new version was started instead
/// (this process must then exit).
pub fn install_at_start(cfg: &crate::config::Config) -> bool {
    #[cfg(windows)]
    {
        if !cfg.updates.auto_install || !can_install() {
            return false;
        }
        let Some((version, staged)) = install_dir().and_then(|dir| find_staged(&dir)) else { return false };
        let args: Vec<String> = std::env::args().skip(1).filter(|a| a != "--wait-port").collect();
        match apply(cfg.launcher.channel, cfg.proxy.port, &staged, version, Handover::Starting(args), true) {
            Ok(()) => return true,
            Err(e) => warn!("installing cinder {version}: {e:#}"),
        }
    }
    #[cfg(not(windows))]
    let _ = cfg;
    false
}

/// Checks now and, if a newer version is out, downloads it when it can be
/// installed automatically. Says so once per version (`manual`: always, and
/// also says when cinder is up to date).
pub async fn refresh(app: &Arc<App>, manual: bool) -> Result<()> {
    let _busy = app.updates.busy.lock().await;
    let newer = match check(app).await {
        Ok(newer) => newer,
        Err(e) => {
            if manual {
                app.notify("cinder could not check for updates", &format!("{e:#}"));
            }
            return Err(e);
        }
    };
    let Some(release) = newer else {
        if manual {
            app.notify(&format!("cinder {} is up to date", Version::current()), "You have the latest version.");
        }
        return Ok(());
    };
    let mut ready = false;
    if app.updates.status().can_install && app.cfg().updates.auto_install {
        match download(app, &release).await {
            Ok(_) => ready = true,
            Err(e) => {
                warn!("downloading cinder {}: {e:#}", release.version);
                app.updates.set(|s| s.error = Some(format!("download failed: {e:#}")));
            }
        }
        app.updates.settle();
    }
    announce(app, &release, ready, manual);
    Ok(())
}

/// Tells the user about a new version, once per version (or always when `manual`).
fn announce(app: &App, release: &Release, ready: bool, manual: bool) {
    let marker = app.paths.root.join("update-notified");
    let version = release.version.to_string();
    if !manual && (!is_primary(app) || std::fs::read_to_string(&marker).is_ok_and(|v| v.trim() == version)) {
        return;
    }
    let _ = std::fs::write(&marker, &version);
    let (title, text) = if ready {
        (
            format!("cinder {version} is ready"),
            "It installs itself when Discord is closed or when your computer starts. \
             To install it now: cinder icon → Update now."
                .to_string(),
        )
    } else if app.updates.status().can_install {
        (format!("cinder {version} is available"), format!("To install it: cinder icon → Update to cinder {version}."))
    } else {
        (
            format!("cinder {version} is available"),
            format!("Download it from the cinder icon → Download cinder {version}."),
        )
    };
    app.notify(&title, &text);
}

/// Installs the newer version now (downloading it first if needed). On
/// success this cinder quits and the new version takes over.
pub async fn install_now(app: &Arc<App>) -> Result<()> {
    if !app.updates.status().can_install {
        bail!("this cinder cannot update itself: download the new version from {RELEASES_PAGE}");
    }
    let _busy = app.updates.busy.lock().await;
    let release = match app.updates.newer() {
        Some(release) => release,
        None => check(app).await?.with_context(|| format!("cinder {} is up to date", Version::current()))?,
    };
    let result = async {
        let staged = download(app, &release).await?;
        app.updates.set(|s| s.phase = Phase::Installing);
        #[cfg(windows)]
        {
            let cfg = app.cfg();
            let (me, port, version) = (cfg.launcher.channel, cfg.proxy.port, release.version);
            tokio::task::spawn_blocking(move || apply(me, port, &staged, version, Handover::Running, true)).await??;
        }
        #[cfg(not(windows))]
        let _ = staged;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => {
            app.request_quit();
            Ok(())
        }
        Err(e) => {
            app.updates.set(|s| s.error = Some(format!("{e:#}")));
            app.updates.settle();
            Err(e)
        }
    }
}

/// Goes back to the version kept from before the last update. Automatic
/// updates are turned off first, or the older version would install the newer
/// one again. On success this cinder quits and the older version takes over.
pub async fn go_back(app: &Arc<App>) -> Result<()> {
    if !app.updates.status().can_install {
        bail!("this cinder cannot replace itself");
    }
    let dir = install_dir().context("cinder is not installed")?;
    let version = previous_in(&dir).context("no earlier version is kept")?;
    let _busy = app.updates.busy.lock().await;
    let previous = dir.join(PREVIOUS_EXE);
    check_runs(&previous, version).await?;
    app.update_cfg(|c| c.updates.auto_install = false);
    info!("going back to cinder {version} (automatic updates turned off)");
    app.updates.set(|s| s.phase = Phase::Installing);
    #[cfg(windows)]
    {
        let cfg = app.cfg();
        let (me, port) = (cfg.launcher.channel, cfg.proxy.port);
        let result =
            tokio::task::spawn_blocking(move || apply(me, port, &previous, version, Handover::Running, false)).await?;
        if let Err(e) = result {
            app.updates.settle();
            return Err(e);
        }
    }
    #[cfg(not(windows))]
    let _ = previous;
    app.request_quit();
    Ok(())
}

/// Channels (Stable, PTB, Canary) installed with the same executable as this cinder.
fn sharing_channels() -> Vec<crate::config::ReleaseChannel> {
    use crate::config::{Paths, ReleaseChannel};
    let Ok(installed) = crate::install::installed_exe() else { return Vec::new() };
    ReleaseChannel::ALL
        .into_iter()
        .filter(|channel| {
            Paths::resolve(*channel)
                .ok()
                .and_then(|paths| crate::install::load_state(&paths))
                .is_some_and(|state| crate::install::same_file(Path::new(&state.exe), &installed))
        })
        .collect()
}

/// The instance that speaks for every channel (the first installed one), so
/// that someone using Stable and PTB is told things once.
fn is_primary(app: &App) -> bool {
    let me = app.cfg().launcher.channel;
    sharing_channels().first().is_none_or(|c| *c == me)
}

/// Is a Discord that this cinder installation serves running? Updates wait
/// until none is.
fn discord_open(app: &App) -> bool {
    use crate::config::{Config, Paths};
    let mut channels = sharing_channels();
    let me = app.cfg().launcher.channel;
    if !channels.contains(&me) {
        channels.push(me);
    }
    channels.into_iter().any(|channel| {
        let launcher = if channel == me {
            app.cfg().launcher.clone()
        } else {
            match Paths::resolve(channel).and_then(|p| Config::load_or_create(&p.config, channel)) {
                Ok(cfg) => cfg.launcher,
                Err(_) => return false,
            }
        };
        crate::launcher::is_running(&launcher)
    })
}

/// After a start: says that cinder was updated (once), and removes what
/// older versions left.
fn after_start(app: &App) {
    let Some(dir) = install_dir() else { return };
    let note = dir.join(UPDATED_FILE);
    if let Ok(text) = std::fs::read_to_string(&note) {
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        let just_updated = value["version"].as_str() == Some(env!("CARGO_PKG_VERSION"));
        if let Some(from) = value["from"].as_str().and_then(Version::parse).filter(|_| just_updated) {
            keep_previous(&dir, from);
        }
        if just_updated && is_primary(app) {
            let _ = std::fs::remove_file(&note);
            info!("updated from {} to {}", value["from"].as_str().unwrap_or("?"), env!("CARGO_PKG_VERSION"));
            app.notify(
                &format!("cinder updated to {}", env!("CARGO_PKG_VERSION")),
                "Discord stayed open and reconnected by itself. What's new: cinder icon → Settings… → Updates.",
            );
        }
    }
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let leftover = name.starts_with("cinder.old")
            || (name.starts_with("cinder-") && name.contains("-download-"))
            || name
                .strip_prefix("cinder-")
                .and_then(|n| n.strip_suffix(".exe"))
                .and_then(Version::parse)
                .is_some_and(|v| v <= Version::current());
        // Fails for files still in use (an old cinder exiting, another download): fine.
        if leftover && std::fs::remove_file(entry.path()).is_ok() {
            info!("removed {name}");
        }
    }
}

/// Checks for updates in the background for as long as cinder runs, and
/// installs a downloaded one once Discord is closed.
pub async fn run(app: Arc<App>) {
    tokio::time::sleep(FIRST_CHECK_AFTER).await;
    {
        let app = app.clone();
        let _ = tokio::task::spawn_blocking(move || after_start(&app)).await;
    }
    let mut last_check: Option<Instant> = None;
    loop {
        let cfg = app.cfg();
        if cfg.updates.check && last_check.is_none_or(|t| t.elapsed() >= CHECK_EVERY) {
            last_check = Some(Instant::now());
            if let Err(e) = refresh(&app, false).await {
                warn!("update check: {e:#}");
            }
        }
        if cfg.updates.auto_install && app.updates.status().phase == Phase::Ready {
            let app2 = app.clone();
            let open = tokio::task::spawn_blocking(move || discord_open(&app2)).await.unwrap_or(true);
            if !open {
                info!("Discord is closed: installing the update");
                if let Err(e) = install_now(&app).await {
                    warn!("installing the update: {e:#}");
                }
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

/// Starts a manual check or install from the tray menu or a command, in the
/// background. Problems are shown as notifications.
pub fn start_from_menu(app: &Arc<App>, rt: &tokio::runtime::Handle) {
    let status = app.updates.status();
    let app = app.clone();
    if status.available && status.can_install {
        rt.spawn(async move {
            if let Err(e) = install_now(&app).await {
                app.notify("cinder could not update", &format!("{e:#}"));
            }
        });
    } else if status.available {
        crate::util::open_url(&status.page);
    } else {
        rt.spawn(async move {
            let _ = refresh(&app, true).await;
        });
    }
}

/// Menu item text, and whether it can be clicked.
pub fn menu_label(s: &Status) -> (String, bool) {
    let latest = s.latest.clone().unwrap_or_default();
    match s.phase {
        Phase::Checking => ("Checking for updates…".into(), false),
        Phase::Downloading => (format!("Downloading cinder {latest}…"), false),
        Phase::Installing => (format!("Installing cinder {latest}…"), false),
        Phase::Ready => (format!("Update now to cinder {latest}"), true),
        Phase::Idle if s.available && s.can_install => (format!("Update to cinder {latest}"), true),
        Phase::Idle if s.available => (format!("Download cinder {latest}…"), true),
        Phase::Idle => ("Check for updates".into(), true),
    }
}

/// One line for `!cinder version`.
pub fn describe(s: &Status) -> String {
    let current = env!("CARGO_PKG_VERSION");
    let latest = s.latest.clone().unwrap_or_default();
    match (s.available, s.phase) {
        (true, Phase::Ready) => format!(
            "⬆️ cinder **{latest}** is downloaded (you have {current}). It installs itself when Discord is closed, \
             or now with `!cinder update`: Discord reconnects by itself."
        ),
        (true, _) if s.can_install => {
            format!("⬆️ cinder **{latest}** is out (you have {current}). `!cinder update` installs it: Discord reconnects by itself.")
        }
        (true, _) => format!("⬆️ cinder **{latest}** is out (you have {current}): {}", s.page),
        (false, _) if s.checked_at.is_some() => format!("✅ cinder **{current}** is up to date."),
        (false, _) => match &s.error {
            Some(e) => format!("🔥 cinder **{current}**. The last update check failed: {e}"),
            None => format!("🔥 cinder **{current}**. `!cinder update` checks for a new version."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(Version::parse("v0.3.0"), Some(Version::release(0, 3, 0)));
        assert_eq!(Version::parse(" 1.10.2 "), Some(Version::release(1, 10, 2)));
        assert!(Version::parse("0.10.0") > Version::parse("0.9.9"));
        assert!(Version::parse("0.4.0-beta.1") < Version::parse("0.4.0-beta.2"));
        assert!(Version::parse("0.4.0-beta.2") < Version::parse("0.4.0-rc.1"));
        assert!(Version::parse("0.4.0-rc.1") < Version::parse("0.4.0"));
        assert!(Version::parse("0.4.0") < Version::parse("0.4.1-alpha.1"));
        assert_eq!(Version::parse("v0.6.0-beta.3").unwrap().to_string(), "0.6.0-beta.3");
        assert!(Version::parse("0.6.0-beta.3").unwrap().is_prerelease());
        assert_eq!(Version::parse("0.4.0-preview.1"), None);
        assert_eq!(Version::parse("0.4.0-beta"), None);
        assert_eq!(Version::parse("0.4"), None);
        assert_eq!(Version::parse("0.4.0.1"), None);
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    fn release_json(tag: &str) -> Value {
        json!({
            "tag_name": tag,
            "html_url": format!("https://github.com/serdeza01/cinder/releases/tag/{tag}"),
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "cinder.exe", "size": 1234, "browser_download_url": "https://github.com/serdeza01/cinder/releases/download/x/cinder.exe" },
                { "name": "cinder-macos.tar.gz", "size": 99, "browser_download_url": "https://example.invalid/mac" },
                { "name": "SHA256SUMS.txt", "size": 10, "browser_download_url": "https://github.com/serdeza01/cinder/releases/download/x/SHA256SUMS.txt" }
            ]
        })
    }

    #[test]
    fn reads_github_releases() {
        let r = parse_release(&release_json("v0.4.0"), false).unwrap();
        assert_eq!(r.version, Version::release(0, 4, 0));
        assert!(r.page.ends_with("/tag/v0.4.0"));
        assert!(r.sums.unwrap().ends_with("SHA256SUMS.txt"));
        if cfg!(windows) {
            assert_eq!(r.exe.unwrap().1, 1234);
        } else {
            assert!(r.exe.is_none());
        }

        let mut pre = release_json("v0.5.0");
        pre["prerelease"] = json!(true);
        assert!(parse_release(&pre, false).is_none());
        assert_eq!(parse_release(&pre, true).unwrap().version.to_string(), "0.5.0");

        let mut elsewhere = release_json("v0.4.0");
        elsewhere["html_url"] = json!("https://evil.example/cinder");
        assert_eq!(parse_release(&elsewhere, false).unwrap().page, RELEASES_PAGE);
    }

    #[test]
    fn beta_picks_the_newest_release_pre_releases_included() {
        let mut beta = release_json("v0.6.0-beta.1");
        beta["prerelease"] = json!(true);
        let list = json!([release_json("v0.5.0"), beta, release_json("v0.4.0")]);
        assert_eq!(newest_release(&list, true).unwrap().version.to_string(), "0.6.0-beta.1");
        assert_eq!(newest_release(&list, false).unwrap().version.to_string(), "0.5.0");
        assert_eq!(newest_release(&release_json("v0.5.0"), false).unwrap().version.to_string(), "0.5.0");
        // A pre-release by its name, even when GitHub does not say so.
        assert!(newest_release(&release_json("v0.7.0-rc.1"), false).is_none());
    }

    #[test]
    fn reads_checksums() {
        let sums = "44F4ACBC0FE7547B6BCF760C664CA4D702ACCB50B5BA9BA6B7C9C58857BA34B9  cinder.exe\n\
                    27ecb2de0d407f0fff4630a9547c1b2882ae01bb0b18af062b6b728ebaae7f1c *cinder-macos.tar.gz\n";
        assert_eq!(
            expected_sha256(sums, "cinder.exe").as_deref(),
            Some("44f4acbc0fe7547b6bcf760c664ca4d702accb50b5ba9ba6b7c9c58857ba34b9")
        );
        assert!(expected_sha256(sums, "cinder-macos.tar.gz").is_some());
        assert!(expected_sha256(sums, "other.exe").is_none());
        assert!(expected_sha256("abc  cinder.exe", "cinder.exe").is_none());
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cinder-update-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn swaps_the_executable_and_keeps_the_old_one() {
        let dir = temp_dir("swap");
        let installed = dir.join("cinder.exe");
        let staged = dir.join("cinder-9.9.9.exe");
        std::fs::write(&installed, "old").unwrap();
        std::fs::write(&staged, "new").unwrap();
        swap(&installed, &staged).unwrap();
        assert_eq!(std::fs::read_to_string(&installed).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(dir.join("cinder.old.exe")).unwrap(), "old");
        assert!(!staged.exists());

        // A failed swap puts the installed executable back.
        assert!(swap(&installed, &dir.join("missing.exe")).is_err());
        assert_eq!(std::fs::read_to_string(&installed).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_the_replaced_version_to_go_back_to() {
        let dir = temp_dir("previous");
        assert_eq!(previous_in(&dir), None);
        std::fs::write(dir.join("cinder.old.exe"), "old").unwrap();
        keep_previous(&dir, Version::release(0, 0, 1));
        assert!(!dir.join("cinder.old.exe").exists());
        assert_eq!(std::fs::read_to_string(dir.join(PREVIOUS_EXE)).unwrap(), "old");
        assert_eq!(previous_in(&dir), Some(Version::release(0, 0, 1)));
        // Never offered when it is not older than this cinder.
        std::fs::write(dir.join(PREVIOUS_FILE), "999.0.0").unwrap();
        assert_eq!(previous_in(&dir), None);
        // Nothing to keep: the earlier one stays.
        keep_previous(&dir, Version::release(0, 0, 2));
        assert_eq!(std::fs::read_to_string(dir.join(PREVIOUS_EXE)).unwrap(), "old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_newest_downloaded_version() {
        let dir = temp_dir("staged");
        for name in ["cinder-0.0.1.exe", "cinder-99.0.0.exe", "cinder-98.0.0.exe", "cinder-99.1.0-download-12.exe"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let (version, path) = find_staged(&dir).unwrap();
        assert_eq!(version, Version::release(99, 0, 0));
        assert!(path.ends_with("cinder-99.0.0.exe"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_one_installer_at_a_time() {
        let dir = temp_dir("lock");
        let first = Lock::take(&dir).unwrap();
        assert!(Lock::take(&dir).is_none());
        drop(first);
        assert!(Lock::take(&dir).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn menu_follows_the_status() {
        let mut s = Updater::new().status();
        assert_eq!(menu_label(&s), ("Check for updates".to_string(), true));
        s.latest = Some("9.0.0".into());
        s.available = true;
        s.can_install = true;
        assert_eq!(menu_label(&s).0, "Update to cinder 9.0.0");
        s.phase = Phase::Downloading;
        assert!(!menu_label(&s).1);
        s.can_install = false;
        s.phase = Phase::Idle;
        assert_eq!(menu_label(&s).0, "Download cinder 9.0.0…");
    }
}
