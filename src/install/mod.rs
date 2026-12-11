//! One-click install and clean uninstall.
//!
//! Install (for each Discord release channel with Phoenix: Stable, PTB, Canary):
//! 1. copies the cinder executable to a fixed place (shared by the channels);
//! 2. installs the local certificate (shared, the system asks for confirmation);
//! 3. starts cinder at login for that channel;
//! 4. on Windows, makes that channel's Discord shortcuts open Discord through
//!    cinder (on macOS, the watchdog restarts Discord through cinder instead).
//!
//! Everything that is changed is backed up in the channel's `install.json`
//! and restored by the uninstall.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{Paths, ReleaseChannel};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
pub use windows::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallState {
    pub exe: String,
    pub version: String,
    /// Discord shortcuts as they were before the install (Windows).
    #[serde(default)]
    pub shortcuts: Vec<ShortcutBackup>,
    /// Discord's own autostart entry, removed while cinder starts Discord (Windows).
    #[serde(default)]
    pub discord_autostart: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShortcutBackup {
    pub path: String,
    pub target: String,
    pub args: String,
    pub icon: String,
}

pub fn load_state(paths: &Paths) -> Option<InstallState> {
    let text = std::fs::read_to_string(&paths.install_state).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_state(paths: &Paths, state: &InstallState) -> Result<()> {
    std::fs::write(&paths.install_state, serde_json::to_string_pretty(state)?)?;
    Ok(())
}

pub fn is_installed(paths: &Paths) -> bool {
    load_state(paths).is_some_and(|s| Path::new(&s.exe).exists())
}

/// Release channels cinder is installed for.
pub fn installed_channels() -> Vec<ReleaseChannel> {
    ReleaseChannel::ALL.into_iter().filter(|c| Paths::resolve(*c).is_ok_and(|p| is_installed(&p))).collect()
}

/// Arguments that start cinder and open a channel's Discord.
pub fn launch_args(channel: ReleaseChannel) -> Vec<String> {
    match channel {
        ReleaseChannel::Stable => vec!["launch".into()],
        other => vec!["launch".into(), "--channel".into(), other.arg().into()],
    }
}

/// Arguments that start cinder in the background for a channel (at login).
pub fn background_args(channel: ReleaseChannel) -> Vec<String> {
    match channel {
        ReleaseChannel::Stable => vec!["background".into()],
        other => vec!["background".into(), "--channel".into(), other.arg().into()],
    }
}

/// Arguments that restart cinder after an update (in the background, Discord
/// untouched). Newer versions must keep accepting them. Only Windows installs
/// updates by itself.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn resume_args(channel: ReleaseChannel) -> Vec<String> {
    let mut args = vec!["resume".to_string()];
    if channel != ReleaseChannel::Stable {
        args.extend(["--channel".to_string(), channel.arg().to_string()]);
    }
    args
}

/// Writes the installed version in these channels' install state (after an update).
pub fn record_version(channels: &[ReleaseChannel], version: &str) {
    for channel in channels {
        let Ok(paths) = Paths::resolve(*channel) else { continue };
        if let Some(mut state) = load_state(&paths) {
            state.version = version.to_string();
            let _ = save_state(&paths, &state);
        }
    }
}

/// Copies the running executable to the install folder (if needed).
pub fn copy_executable() -> Result<std::path::PathBuf> {
    let exe = installed_exe()?;
    let current = std::env::current_exe()?;
    if !same_file(&current, &exe) {
        std::fs::create_dir_all(exe.parent().context("install folder")?)?;
        std::fs::copy(&current, &exe).with_context(|| format!("copying cinder to {}", exe.display()))?;
    }
    Ok(exe)
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_specific_arguments() {
        assert_eq!(launch_args(ReleaseChannel::Stable), vec!["launch"]);
        assert_eq!(launch_args(ReleaseChannel::Ptb), vec!["launch", "--channel", "ptb"]);
        assert_eq!(background_args(ReleaseChannel::Canary), vec!["background", "--channel", "canary"]);
        assert_eq!(resume_args(ReleaseChannel::Stable), vec!["resume"]);
        assert_eq!(resume_args(ReleaseChannel::Ptb), vec!["resume", "--channel", "ptb"]);
    }

    #[test]
    fn parses_old_install_states() {
        let state: InstallState = serde_json::from_str(r#"{"exe":"x","version":"0.2.0"}"#).unwrap();
        assert!(state.shortcuts.is_empty());
    }
}
