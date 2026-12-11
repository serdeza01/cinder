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

use crate::config::{LaunchVia, LauncherConfig, ReleaseChannel};
use crate::state::App;

pub fn exe_name(channel: ReleaseChannel) -> &'static str {
    match channel {
        ReleaseChannel::Stable => "Discord.exe",
        ReleaseChannel::Ptb => "DiscordPTB.exe",
        ReleaseChannel::Canary => "DiscordCanary.exe",
    }
}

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

fn parse_version(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// Newest `phoenix-<version>` folder containing the executable.
pub fn latest_phoenix_dir(root: &Path, channel: ReleaseChannel) -> Result<PathBuf> {
    let mut best: Option<(Vec<u64>, PathBuf)> = None;
    for entry in std::fs::read_dir(root).with_context(|| format!("Discord folder not found: {}", root.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(version) = name.strip_prefix("phoenix-") else { continue };
        if !entry.path().join(exe_name(channel)).exists() {
            continue;
        }
        let v = parse_version(version);
        if best.as_ref().is_none_or(|(bv, _)| v > *bv) {
            best = Some((v, entry.path()));
        }
    }
    best.map(|(_, p)| p).with_context(|| format!("no Discord Phoenix install found in {}", root.display()))
}

/// Release channels with Discord Phoenix installed on this PC.
pub fn phoenix_channels() -> Vec<ReleaseChannel> {
    ReleaseChannel::ALL
        .into_iter()
        .filter(|channel| {
            let cfg = LauncherConfig { channel: *channel, ..Default::default() };
            discord_root(&cfg).is_ok_and(|root| latest_phoenix_dir(&root, *channel).is_ok())
        })
        .collect()
}

fn is_phoenix_exe(exe: &Path, root: &Path) -> bool {
    exe.starts_with(root)
        && exe.parent().and_then(|p| p.file_name()).is_some_and(|n| n.to_string_lossy().starts_with("phoenix-"))
}

pub fn proxy_flag(port: u16) -> String {
    format!("--proxy-server=http://127.0.0.1:{port}")
}

/// Running Phoenix processes (pid, is the main process, command line).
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

    fn phoenix(&mut self, root: &Path, channel: ReleaseChannel) -> Vec<PhoenixProcess> {
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, self.kind);
        self.sys
            .processes()
            .iter()
            .filter_map(|(pid, p)| {
                let exe = p.exe()?;
                if !is_phoenix_exe(exe, root) {
                    return None;
                }
                let main = exe.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(exe_name(channel)));
                Some(PhoenixProcess { pid: *pid, main, cmd: format!("{:?}", p.cmd()) })
            })
            .collect()
    }

    fn kill(&mut self, root: &Path, channel: ReleaseChannel) -> usize {
        let pids: Vec<sysinfo::Pid> = self.phoenix(root, channel).iter().map(|p| p.pid).collect();
        pids.iter().filter(|pid| self.sys.process(**pid).is_some_and(|p| p.kill())).count()
    }
}

fn wait_until_closed(procs: &mut Processes, root: &Path, channel: ReleaseChannel) {
    for _ in 0..50 {
        if procs.phoenix(root, channel).is_empty() {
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

fn phoenix_exe(cfg: &LauncherConfig) -> Result<PathBuf> {
    let root = discord_root(cfg)?;
    let app_dir = latest_phoenix_dir(&root, cfg.channel)?;
    Ok(match cfg.launch_via {
        LaunchVia::Launcher if root.join(exe_name(cfg.channel)).exists() => root.join(exe_name(cfg.channel)),
        _ => app_dir.join(exe_name(cfg.channel)),
    })
}

/// Starts Phoenix through cinder. If it is already running through cinder,
/// Phoenix just brings its window to the front.
pub fn launch(cfg: &LauncherConfig, port: u16, extra_args: &[&str]) -> Result<()> {
    let exe = phoenix_exe(cfg)?;
    let proxy_url = format!("http://127.0.0.1:{port}");
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap_or(Path::new(".")));
    // Phoenix reads `--proxy-server` (like Chromium) before the Windows proxy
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
    let root = discord_root(&cfg.launcher)?;
    let mut procs = Processes::new();
    let flag = proxy_flag(cfg.proxy.port);
    let running = procs.phoenix(&root, cfg.launcher.channel);
    if running.iter().any(|p| p.main && !p.cmd.contains(&flag)) {
        let n = procs.kill(&root, cfg.launcher.channel);
        info!("Discord Phoenix was running without cinder: closed ({n} process(es))");
        wait_until_closed(&mut procs, &root, cfg.launcher.channel);
    }
    launch(&cfg.launcher, cfg.proxy.port, extra_args)
}

/// Closes Phoenix and restarts it without cinder (when cinder quits), so that
/// Discord keeps working.
pub fn restart_without_cinder(app: &App) -> Result<()> {
    let cfg = app.cfg();
    let root = discord_root(&cfg.launcher)?;
    let mut procs = Processes::new();
    let flag = proxy_flag(cfg.proxy.port);
    if !procs.phoenix(&root, cfg.launcher.channel).iter().any(|p| p.main && p.cmd.contains(&flag)) {
        return Ok(());
    }
    procs.kill(&root, cfg.launcher.channel);
    wait_until_closed(&mut procs, &root, cfg.launcher.channel);
    let exe = phoenix_exe(&cfg.launcher)?;
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap_or(Path::new(".")));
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
                let Ok(root) = discord_root(&cfg.launcher) else { continue };
                let flag = proxy_flag(cfg.proxy.port);
                let detached =
                    procs.phoenix(&root, cfg.launcher.channel).iter().any(|p| p.main && !p.cmd.contains(&flag));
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

    #[test]
    fn recognizes_phoenix_executables() {
        let root = Path::new(r"C:\Users\x\AppData\Local\Discord");
        assert!(is_phoenix_exe(&root.join(r"phoenix-2.0.1\Discord.exe"), root));
        assert!(!is_phoenix_exe(&root.join(r"app-1.0.9272\Discord.exe"), root));
        assert!(!is_phoenix_exe(Path::new(r"C:\Program Files\Other\phoenix-1\Discord.exe"), root));
    }

    #[test]
    fn proxy_flag_matches_debug_command_line() {
        let args = vec![
            std::ffi::OsString::from(r"C:\x\Discord.exe"),
            std::ffi::OsString::from("--proxy-server=http://127.0.0.1:47815"),
        ];
        assert!(format!("{args:?}").contains(&proxy_flag(47815)));
    }
}
