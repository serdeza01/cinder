//! Lancement de Discord Phoenix avec le proxy (variables `HTTPS_PROXY`…).
//!
//! Seul le processus lancé par cinder passe par le proxy : le reste du système
//! (navigateurs, autres applis) n'est pas touché.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};
use tracing::info;

use crate::config::{LaunchVia, LauncherConfig, ReleaseChannel};

fn exe_name(channel: ReleaseChannel) -> &'static str {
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
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA introuvable")?;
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

/// `phoenix-<version>` le plus récent qui contient l'exécutable.
pub fn latest_phoenix_dir(root: &Path, channel: ReleaseChannel) -> Result<PathBuf> {
    let mut best: Option<(Vec<u64>, PathBuf)> = None;
    for entry in std::fs::read_dir(root).with_context(|| format!("dossier Discord introuvable : {}", root.display()))? {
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
    best.map(|(_, p)| p)
        .with_context(|| format!("aucune installation Phoenix trouvée dans {}", root.display()))
}

fn system_with_exes() -> System {
    let kind = ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet);
    let mut sys = System::new_with_specifics(RefreshKind::new().with_processes(kind));
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    sys
}

fn is_phoenix_exe(exe: &Path, root: &Path) -> bool {
    exe.starts_with(root)
        && exe
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n.to_string_lossy().starts_with("phoenix-"))
}

/// PIDs des processus Phoenix en cours (exécutables dans `phoenix-*`).
pub fn running_phoenix(root: &Path) -> Vec<u32> {
    let sys = system_with_exes();
    sys.processes()
        .iter()
        .filter(|(_, p)| p.exe().is_some_and(|exe| is_phoenix_exe(exe, root)))
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

pub fn kill_phoenix(root: &Path) -> usize {
    let sys = system_with_exes();
    let mut n = 0;
    for p in sys.processes().values() {
        if p.exe().is_some_and(|exe| is_phoenix_exe(exe, root)) && p.kill() {
            n += 1;
        }
    }
    n
}

pub fn launch(cfg: &LauncherConfig, proxy: SocketAddr, restart: bool) -> Result<()> {
    let root = discord_root(cfg)?;
    let app_dir = latest_phoenix_dir(&root, cfg.channel)?;

    if !running_phoenix(&root).is_empty() {
        if !restart {
            bail!(
                "Discord Phoenix est déjà ouvert. Quitte-le complètement (clic droit sur l'icône \
                 près de l'horloge > Quitter Discord) puis relance cinder, ou lance `cinder run --restart`."
            );
        }
        let n = kill_phoenix(&root);
        info!("Phoenix fermé ({n} processus)");
        for _ in 0..50 {
            if running_phoenix(&root).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    let exe = match cfg.launch_via {
        LaunchVia::Launcher if root.join(exe_name(cfg.channel)).exists() => root.join(exe_name(cfg.channel)),
        _ => app_dir.join(exe_name(cfg.channel)),
    };
    let proxy_url = format!("http://{proxy}");
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap_or(&root));
    // Phoenix lit l'option `--proxy-server` (comme Chromium) avant les réglages
    // proxy de Windows. Les variables d'environnement servent de secours.
    cmd.arg(format!("--proxy-server={proxy_url}"));
    for var in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        cmd.env(var, &proxy_url);
    }
    cmd.env("NO_PROXY", "localhost,127.0.0.1,::1");
    cmd.env("no_proxy", "localhost,127.0.0.1,::1");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    cmd.spawn().with_context(|| format!("impossible de lancer {}", exe.display()))?;
    info!("Phoenix lancé : {}", exe.display());
    Ok(())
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
}
