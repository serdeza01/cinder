//! Starting Discord Phoenix through cinder, and watching it.
//!
//! Phoenix is started with `--proxy-server=http://127.0.0.1:<port>`: only that
//! process goes through cinder, the rest of the system is not affected. If
//! Phoenix is started some other way (old shortcut, `discord://` link, update),
//! the watchdog restarts it through cinder.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};
use tracing::{info, warn};

use crate::config::{LauncherConfig, ReleaseChannel};
use crate::state::App;

/// Where a channel's Discord Phoenix is installed.
#[derive(Debug, Clone)]
pub struct PhoenixInstall {
    /// Processes whose executable is under this folder belong to Phoenix.
    pub root: PathBuf,
    /// Main executable, started by cinder.
    pub exe: PathBuf,
}

impl PhoenixInstall {
    fn owns(&self, exe: &Path) -> bool {
        platform::owns(self, exe)
    }

    fn is_main(&self, exe: &Path) -> bool {
        exe.file_name() == self.exe.file_name() && self.owns(exe)
    }
}

fn parse_version(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// Newest `phoenix-<version>` folder of `root` for which `check` is true.
fn latest_versioned_dir(root: &Path, check: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut best: Option<(Vec<u64>, PathBuf)> = None;
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(version) = name.strip_prefix("phoenix-") else { continue };
        if !check(&entry.path()) {
            continue;
        }
        let v = parse_version(version);
        if best.as_ref().is_none_or(|(bv, _)| v > *bv) {
            best = Some((v, entry.path()));
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use crate::config::LaunchVia;

    pub fn exe_name(channel: ReleaseChannel) -> &'static str {
        match channel {
            ReleaseChannel::Stable => "Discord.exe",
            ReleaseChannel::Ptb => "DiscordPTB.exe",
            ReleaseChannel::Canary => "DiscordCanary.exe",
        }
    }

    /// `%LOCALAPPDATA%\Discord` (or `DiscordPTB`, `DiscordCanary`).
    pub fn discord_root(cfg: &LauncherConfig) -> Result<PathBuf> {
        if !cfg.discord_dir.trim().is_empty() {
            return Ok(PathBuf::from(cfg.discord_dir.trim()));
        }
        let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
        let folder = match cfg.channel {
            ReleaseChannel::Stable => "Discord",
            ReleaseChannel::Ptb => "DiscordPTB",
            ReleaseChannel::Canary => "DiscordCanary",
        };
        Ok(PathBuf::from(local).join(folder))
    }

    /// `<root>\phoenix-<newest version>\Discord.exe`.
    pub fn locate(cfg: &LauncherConfig) -> Result<PhoenixInstall> {
        let root = discord_root(cfg)?;
        let exe = exe_name(cfg.channel);
        let app_dir = latest_versioned_dir(&root, |dir| dir.join(exe).exists())
            .with_context(|| format!("no Discord Phoenix install found in {}", root.display()))?;
        let exe = match cfg.launch_via {
            LaunchVia::Launcher if root.join(exe).exists() => root.join(exe),
            _ => app_dir.join(exe),
        };
        Ok(PhoenixInstall { root, exe })
    }

    /// Phoenix executables live in `<root>\phoenix-<version>\`.
    pub fn owns(install: &PhoenixInstall, exe: &Path) -> bool {
        exe.starts_with(&install.root)
            && exe.parent().and_then(|p| p.file_name()).is_some_and(|n| n.to_string_lossy().starts_with("phoenix-"))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    fn home() -> Result<PathBuf> {
        Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?))
    }

    fn app_names(channel: ReleaseChannel) -> &'static [&'static str] {
        match channel {
            ReleaseChannel::Stable => &["Discord Phoenix", "Discord"],
            ReleaseChannel::Ptb => &["Discord PTB Phoenix", "Discord PTB"],
            ReleaseChannel::Canary => &["Discord Canary Phoenix", "Discord Canary"],
        }
    }

    fn support_folder(channel: ReleaseChannel) -> &'static str {
        match channel {
            ReleaseChannel::Stable => "discord",
            ReleaseChannel::Ptb => "discordptb",
            ReleaseChannel::Canary => "discordcanary",
        }
    }

    /// First `.app` bundle in `dir` (or `dir` itself), up to two levels deep.
    fn find_app(dir: &Path) -> Option<PathBuf> {
        if dir.extension().is_some_and(|e| e == "app") {
            return Some(dir.to_path_buf());
        }
        let entries = std::fs::read_dir(dir).ok()?;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "app") {
                return Some(path);
            }
            if path.is_dir() {
                subdirs.push(path);
            }
        }
        subdirs.iter().find_map(|d| {
            std::fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "app"))
        })
    }

    /// Main executable of an app bundle (`Contents/MacOS/<name>`).
    fn bundle_exe(app: &Path) -> Option<PathBuf> {
        let macos = app.join("Contents/MacOS");
        let stem = app.file_stem()?.to_string_lossy().to_string();
        if macos.join(&stem).is_file() {
            return Some(macos.join(stem));
        }
        std::fs::read_dir(&macos).ok()?.flatten().map(|e| e.path()).find(|p| p.is_file())
    }

    /// Looks for Phoenix: the `discord_dir` setting, then Discord's data folder
    /// (`~/Library/Application Support/discord/phoenix-<version>`), then
    /// `/Applications` and `~/Applications`.
    pub fn locate(cfg: &LauncherConfig) -> Result<PhoenixInstall> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if !cfg.discord_dir.trim().is_empty() {
            candidates.push(PathBuf::from(cfg.discord_dir.trim()));
        }
        let home = home()?;
        let support = home.join("Library/Application Support").join(support_folder(cfg.channel));
        if let Some(dir) = latest_versioned_dir(&support, |d| find_app(d).is_some()) {
            candidates.push(dir);
        }
        for name in app_names(cfg.channel) {
            candidates.push(PathBuf::from("/Applications").join(format!("{name}.app")));
            candidates.push(home.join("Applications").join(format!("{name}.app")));
        }
        for candidate in candidates {
            if let Some(app) = find_app(&candidate) {
                if let Some(exe) = bundle_exe(&app) {
                    return Ok(PhoenixInstall { root: app, exe });
                }
            }
        }
        anyhow::bail!(
            "Discord Phoenix ({}) was not found. Set `discord_dir` in cinder's config to its .app bundle.",
            cfg.channel.label()
        )
    }

    /// Phoenix executables live inside its app bundle.
    pub fn owns(install: &PhoenixInstall, exe: &Path) -> bool {
        exe.starts_with(&install.root)
    }
}

#[cfg(windows)]
pub use platform::discord_root;
pub use platform::locate;

/// Release channels with Discord Phoenix installed on this computer.
pub fn phoenix_channels() -> Vec<ReleaseChannel> {
    ReleaseChannel::ALL
        .into_iter()
        .filter(|channel| locate(&LauncherConfig { channel: *channel, ..Default::default() }).is_ok())
        .collect()
}

pub fn proxy_flag(port: u16) -> String {
    format!("--proxy-server=http://127.0.0.1:{port}")
}

/// A running Phoenix process.
struct PhoenixProcess {
    pid: sysinfo::Pid,
    main: bool,
    cmd: String,
}

struct Processes {
    sys: System,
    kind: ProcessRefreshKind,
}

impl Processes {
    fn new() -> Self {
        let kind = ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet).with_cmd(UpdateKind::OnlyIfNotSet);
        let sys = System::new_with_specifics(RefreshKind::new().with_processes(kind));
        Self { sys, kind }
    }

    fn phoenix(&mut self, install: &PhoenixInstall) -> Vec<PhoenixProcess> {
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, self.kind);
        self.sys
            .processes()
            .iter()
            .filter_map(|(pid, p)| {
                let exe = p.exe()?;
                if !install.owns(exe) {
                    return None;
                }
                Some(PhoenixProcess { pid: *pid, main: install.is_main(exe), cmd: format!("{:?}", p.cmd()) })
            })
            .collect()
    }

    fn kill(&mut self, install: &PhoenixInstall) -> usize {
        let pids: Vec<sysinfo::Pid> = self.phoenix(install).iter().map(|p| p.pid).collect();
        pids.iter().filter(|pid| self.sys.process(**pid).is_some_and(|p| p.kill())).count()
    }
}

fn wait_until_closed(procs: &mut Processes, install: &PhoenixInstall) {
    for _ in 0..50 {
        if procs.phoenix(install).is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn spawn_detached(mut cmd: Command) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()?;
    Ok(())
}

/// Starts Phoenix through cinder. If it is already running through cinder,
/// Phoenix just brings its window to the front.
pub fn launch(cfg: &LauncherConfig, port: u16, extra_args: &[&str]) -> Result<()> {
    let exe = locate(cfg)?.exe;
    let proxy_url = format!("http://127.0.0.1:{port}");
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap_or(Path::new(".")));
    // Phoenix reads `--proxy-server` (like Chromium) before the system proxy
    // settings. The environment variables are a fallback.
    cmd.arg(proxy_flag(port)).args(extra_args);
    for var in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        cmd.env(var, &proxy_url);
    }
    cmd.env("NO_PROXY", "localhost,127.0.0.1,::1");
    spawn_detached(cmd).with_context(|| format!("cannot start {}", exe.display()))?;
    info!("Discord Phoenix started through cinder");
    Ok(())
}

/// Makes sure Phoenix runs through cinder: restarts it if it runs without.
pub fn ensure_running(app: &App, extra_args: &[&str]) -> Result<()> {
    let cfg = app.cfg();
    let install = locate(&cfg.launcher)?;
    let mut procs = Processes::new();
    let flag = proxy_flag(cfg.proxy.port);
    if procs.phoenix(&install).iter().any(|p| p.main && !p.cmd.contains(&flag)) {
        let n = procs.kill(&install);
        info!("Discord Phoenix was running without cinder: closed ({n} process(es))");
        wait_until_closed(&mut procs, &install);
    }
    launch(&cfg.launcher, cfg.proxy.port, extra_args)
}

/// Closes Phoenix and restarts it without cinder (when cinder quits), so that
/// Discord keeps working.
pub fn restart_without_cinder(app: &App) -> Result<()> {
    let cfg = app.cfg();
    let install = locate(&cfg.launcher)?;
    let mut procs = Processes::new();
    let flag = proxy_flag(cfg.proxy.port);
    if !procs.phoenix(&install).iter().any(|p| p.main && p.cmd.contains(&flag)) {
        return Ok(());
    }
    procs.kill(&install);
    wait_until_closed(&mut procs, &install);
    let mut cmd = Command::new(&install.exe);
    cmd.current_dir(install.exe.parent().unwrap_or(Path::new(".")));
    spawn_detached(cmd)?;
    info!("Discord Phoenix restarted without cinder");
    Ok(())
}

/// Restarts Phoenix through cinder whenever it is started without it.
pub fn spawn_watchdog(app: Arc<App>) {
    std::thread::Builder::new()
        .name("cinder-watchdog".into())
        .spawn(move || {
            let mut procs = Processes::new();
            let mut last_restart: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_millis(800));
                let cfg = app.cfg();
                if !cfg.general.auto_attach {
                    continue;
                }
                if last_restart.is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
                    continue;
                }
                let Ok(install) = locate(&cfg.launcher) else { continue };
                let flag = proxy_flag(cfg.proxy.port);
                let detached = procs.phoenix(&install).iter().any(|p| p.main && !p.cmd.contains(&flag));
                if detached {
                    info!("Discord Phoenix was started without cinder: restarting it through cinder");
                    last_restart = Some(Instant::now());
                    if let Err(e) = ensure_running(&app, &[]) {
                        warn!("restarting Discord Phoenix: {e:#}");
                    }
                }
            }
        })
        .expect("watchdog thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(parse_version("2.0.101321") > parse_version("2.0.101304"));
        assert!(parse_version("2.1.0") > parse_version("2.0.999999"));
    }

    #[cfg(windows)]
    #[test]
    fn recognizes_phoenix_executables() {
        let root = PathBuf::from(r"C:\Users\x\AppData\Local\Discord");
        let install = PhoenixInstall { exe: root.join(r"phoenix-2.0.1\Discord.exe"), root: root.clone() };
        assert!(install.owns(&root.join(r"phoenix-2.0.1\Discord.exe")));
        assert!(install.is_main(&root.join(r"phoenix-2.0.2\Discord.exe")));
        assert!(!install.is_main(&root.join(r"phoenix-2.0.1\Discord Helper (Crash Handler).exe")));
        assert!(!install.owns(&root.join(r"app-1.0.9272\Discord.exe")));
        assert!(!install.owns(Path::new(r"C:\Program Files\Other\phoenix-1\Discord.exe")));
    }

    #[test]
    fn proxy_flag_matches_debug_command_line() {
        let args = vec![
            std::ffi::OsString::from("Discord"),
            std::ffi::OsString::from("--proxy-server=http://127.0.0.1:47815"),
        ];
        assert!(format!("{args:?}").contains(&proxy_flag(47815)));
    }
}
