//! macOS install (experimental): `~/Library/Application Support/cinder/bin`,
//! a LaunchAgent per channel for the login start. Discord's Dock icon cannot
//! be redirected: the watchdog restarts Discord through cinder instead.

use std::path::PathBuf;

use anyhow::{Context, Result};
use tracing::{info, warn};

use super::{background_args, copy_executable, load_state, save_state};
use crate::ca::{self, Ca};
use crate::config::{Config, Paths, ReleaseChannel};

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?))
}

pub fn installed_exe() -> Result<PathBuf> {
    Ok(home()?.join("Library/Application Support/cinder/bin/cinder"))
}

fn launch_agent(channel: ReleaseChannel) -> Result<(String, PathBuf)> {
    let label = match channel.folder() {
        Some(sub) => format!("app.cinder.{sub}"),
        None => "app.cinder".to_string(),
    };
    let path = home()?.join("Library/LaunchAgents").join(format!("{label}.plist"));
    Ok((label, path))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn autostart_enabled(channel: ReleaseChannel) -> bool {
    launch_agent(channel).is_ok_and(|(_, path)| path.exists())
}

pub fn set_autostart(channel: ReleaseChannel, enabled: bool) -> Result<()> {
    let (label, path) = launch_agent(channel)?;
    if !enabled {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let exe = installed_exe()?;
    let mut args = format!("    <string>{}</string>\n", xml_escape(&exe.display().to_string()));
    for a in background_args(channel) {
        args.push_str(&format!("    <string>{}</string>\n", xml_escape(&a)));
    }
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{label}</string>\n  \
         <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n  <key>RunAtLoad</key>\n  <true/>\n</dict>\n</plist>\n"
    );
    std::fs::create_dir_all(path.parent().context("LaunchAgents folder")?)?;
    std::fs::write(&path, plist)?;
    Ok(())
}

/// Nothing to repair on macOS (no shortcut is changed).
pub fn repair_shortcuts(_paths: &Paths, _cfg: &Config) {}

/// Installs cinder for one release channel. Returns the installed executable.
pub fn install(paths: &Paths, cfg: &Config, ca: &Ca) -> Result<PathBuf> {
    let channel = cfg.launcher.channel;
    let exe = copy_executable()?;
    ca::install(paths, ca)?;
    set_autostart(channel, true)?;
    let mut state = load_state(paths).unwrap_or_default();
    state.exe = exe.display().to_string();
    state.version = env!("CARGO_PKG_VERSION").to_string();
    save_state(paths, &state)?;
    info!("installed for {}", channel.label());
    Ok(exe)
}

pub fn uninstall_channel(paths: &Paths, cfg: &Config) -> Result<()> {
    set_autostart(cfg.launcher.channel, false)?;
    let _ = std::fs::remove_file(&paths.install_state);
    info!("uninstalled for {}", cfg.launcher.channel.label());
    Ok(())
}

pub fn uninstall_everything(ca: &Ca) -> Result<()> {
    for channel in ReleaseChannel::ALL {
        let paths = Paths::resolve(channel)?;
        if load_state(&paths).is_none() {
            continue;
        }
        let cfg = Config::load_or_create(&paths.config, channel)?;
        uninstall_channel(&paths, &cfg)?;
    }
    if let Err(e) = ca::uninstall(ca) {
        warn!("removing the certificate: {e:#}");
    }
    if let Some(dir) = installed_exe()?.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(())
}
