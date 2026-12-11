//! One-click install and clean uninstall.
//!
//! Install:
//! 1. copies `cinder.exe` to `%LOCALAPPDATA%\Programs\cinder`;
//! 2. installs the local certificate (Windows asks for confirmation);
//! 3. starts cinder with Windows (it replaces Discord's own autostart entry);
//! 4. makes the Discord shortcuts (Start menu, desktop, taskbar) open Discord
//!    through cinder, and adds a "cinder" Start menu shortcut.
//!
//! Everything that is changed is backed up in `install.json` and restored by
//! the uninstall.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

use crate::ca::{self, Ca};
use crate::config::{Config, Paths, ReleaseChannel};
use crate::launcher;
use crate::util::hidden_command;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "cinder";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallState {
    pub exe: String,
    pub version: String,
    /// Discord shortcuts as they were before the install.
    pub shortcuts: Vec<ShortcutBackup>,
    /// Discord's own autostart entry, removed while cinder starts Discord.
    pub discord_autostart: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShortcutBackup {
    pub path: String,
    pub target: String,
    pub args: String,
    pub icon: String,
}

pub fn installed_exe() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(local).join("Programs").join("cinder").join("cinder.exe"))
}

pub fn load_state(paths: &Paths) -> Option<InstallState> {
    let text = std::fs::read_to_string(&paths.install_state).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_state(paths: &Paths, state: &InstallState) -> Result<()> {
    std::fs::write(&paths.install_state, serde_json::to_string_pretty(state)?)?;
    Ok(())
}

/// Name of Discord's autostart value for a release channel.
fn discord_run_value(channel: ReleaseChannel) -> &'static str {
    match channel {
        ReleaseChannel::Stable => "Discord",
        ReleaseChannel::Ptb => "DiscordPTB",
        ReleaseChannel::Canary => "DiscordCanary",
    }
}

fn run_key() -> Result<RegKey> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    Ok(key)
}

pub fn autostart_enabled() -> bool {
    run_key().ok().and_then(|k| k.get_value::<String, _>(RUN_VALUE).ok()).is_some()
}

pub fn set_autostart(enabled: bool) -> Result<()> {
    let key = run_key()?;
    if enabled {
        let exe = installed_exe()?;
        key.set_value(RUN_VALUE, &format!("\"{}\" background", exe.display()))?;
    } else {
        let _ = key.delete_value(RUN_VALUE);
    }
    Ok(())
}

/// PowerShell script for the shortcuts, driven by environment variables
/// (no quoting issues with paths).
const SHORTCUT_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$sh = New-Object -ComObject WScript.Shell
$mode = $env:CINDER_MODE
$exe = $env:CINDER_EXE
$dd = $env:CINDER_DISCORD_DIR
$own = Join-Path ([Environment]::GetFolderPath('Programs')) 'cinder.lnk'
if ($mode -eq 'restore') {
  foreach ($b in @($env:CINDER_DATA | ConvertFrom-Json)) {
    if ($b.path -and (Test-Path -LiteralPath $b.path)) {
      $s = $sh.CreateShortcut($b.path); $s.TargetPath = $b.target; $s.Arguments = $b.args; $s.IconLocation = $b.icon; $s.Save()
    }
  }
  Remove-Item -LiteralPath $own -ErrorAction SilentlyContinue
  '[]'; exit 0
}
if ($mode -eq 'create') {
  $s = $sh.CreateShortcut($own); $s.TargetPath = $exe; $s.Arguments = ''; $s.Description = 'cinder for Discord Phoenix'; $s.Save()
  '[]'; exit 0
}
$dirs = @([Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('Desktop'), (Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar'))
$targets = @((Join-Path $dd 'Discord.exe'), (Join-Path $dd 'DiscordPTB.exe'), (Join-Path $dd 'DiscordCanary.exe'), (Join-Path $dd 'Update.exe'))
$found = @()
foreach ($d in $dirs) {
  Get-ChildItem -LiteralPath $d -Filter *.lnk -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
    $s = $sh.CreateShortcut($_.FullName)
    $t = [string]$s.TargetPath
    if ($t -and ($targets -contains $t)) {
      $found += [pscustomobject]@{ path = $_.FullName; target = $t; args = [string]$s.Arguments; icon = [string]$s.IconLocation }
      if ($mode -eq 'patch') {
        if (-not $s.IconLocation -or $s.IconLocation -eq ',0') { $s.IconLocation = "$t,0" }
        $s.TargetPath = $exe; $s.Arguments = 'launch'; $s.Save()
      }
    }
  }
}
ConvertTo-Json -InputObject @($found) -Compress
"#;

fn run_shortcut_script(mode: &str, exe: &Path, discord_dir: &Path, data: &str) -> Result<Vec<ShortcutBackup>> {
    let out = hidden_command("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SHORTCUT_SCRIPT])
        .env("CINDER_MODE", mode)
        .env("CINDER_EXE", exe)
        .env("CINDER_DISCORD_DIR", discord_dir)
        .env("CINDER_DATA", data)
        .output()
        .context("running PowerShell")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(text).with_context(|| format!("unexpected PowerShell output: {text}"))?;
    let list = match value {
        Value::Array(items) => items,
        Value::Null => Vec::new(),
        other => vec![other],
    };
    Ok(list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

/// Makes the Discord shortcuts open Discord through cinder. Returns the
/// shortcuts as they were (only those not already pointing to cinder).
fn patch_shortcuts(cfg: &Config, exe: &Path) -> Result<Vec<ShortcutBackup>> {
    let discord_dir = launcher::discord_root(&cfg.launcher)?;
    run_shortcut_script("patch", exe, &discord_dir, "")
}

/// After a Discord update, its shortcuts may point to Discord again.
pub fn repair_shortcuts(paths: &Paths, cfg: &Config) {
    let Some(mut state) = load_state(paths) else { return };
    let exe = PathBuf::from(&state.exe);
    match patch_shortcuts(cfg, &exe) {
        Ok(found) if !found.is_empty() => {
            info!("{} Discord shortcut(s) pointed to Discord again: fixed", found.len());
            for b in found {
                if !state.shortcuts.iter().any(|s| s.path == b.path) {
                    state.shortcuts.push(b);
                }
            }
            let _ = save_state(paths, &state);
        }
        Ok(_) => {}
        Err(e) => warn!("checking the Discord shortcuts: {e:#}"),
    }
}

/// Installs cinder. Returns the path of the installed executable.
pub fn install(paths: &Paths, cfg: &Config, ca: &Ca) -> Result<PathBuf> {
    let exe = installed_exe()?;
    let current = std::env::current_exe()?;
    if !same_file(&current, &exe) {
        std::fs::create_dir_all(exe.parent().context("install folder")?)?;
        std::fs::copy(&current, &exe).with_context(|| format!("copying cinder to {}", exe.display()))?;
    }

    ca::install(paths, ca)?;

    let mut state = load_state(paths).unwrap_or_default();
    state.exe = exe.display().to_string();
    state.version = env!("CARGO_PKG_VERSION").to_string();

    // Discord's own autostart would start it without cinder: cinder takes over.
    let key = run_key()?;
    let discord_value = discord_run_value(cfg.launcher.channel);
    if let Ok(value) = key.get_value::<String, _>(discord_value) {
        state.discord_autostart = Some(value);
        let _ = key.delete_value(discord_value);
    }
    set_autostart(true)?;

    for b in patch_shortcuts(cfg, &exe)? {
        if !state.shortcuts.iter().any(|s| s.path == b.path) {
            state.shortcuts.push(b);
        }
    }
    let discord_dir = launcher::discord_root(&cfg.launcher)?;
    run_shortcut_script("create", &exe, &discord_dir, "")?;

    save_state(paths, &state)?;
    info!("installed in {} ({} Discord shortcut(s) updated)", exe.display(), state.shortcuts.len());
    Ok(exe)
}

/// Restores everything the install changed.
pub fn uninstall(paths: &Paths, cfg: &Config, ca: &Ca) -> Result<()> {
    let state = load_state(paths).unwrap_or_default();
    let discord_dir = launcher::discord_root(&cfg.launcher)?;
    let exe = installed_exe()?;
    run_shortcut_script("restore", &exe, &discord_dir, &serde_json::to_string(&state.shortcuts)?)?;

    set_autostart(false)?;
    if let Some(value) = &state.discord_autostart {
        run_key()?.set_value(discord_run_value(cfg.launcher.channel), value)?;
    }
    if let Err(e) = ca::uninstall(ca) {
        warn!("removing the certificate: {e:#}");
    }
    let _ = std::fs::remove_file(&paths.install_state);

    // The running executable cannot delete itself: a hidden command does it
    // a few seconds after cinder exits.
    let dir = exe.parent().map(Path::to_path_buf);
    if let Some(dir) = dir {
        let _ = hidden_command("cmd").args(["/C", "ping -n 4 127.0.0.1 >NUL & rmdir /S /Q"]).arg(&dir).spawn();
    }
    info!("uninstalled");
    Ok(())
}

pub fn is_installed(paths: &Paths) -> bool {
    load_state(paths).is_some_and(|s| Path::new(&s.exe).exists())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shortcut_backups() {
        let value: Value =
            serde_json::from_str(r#"[{"path":"C:\\a.lnk","target":"C:\\D\\Discord.exe","args":"","icon":",0"}]"#)
                .unwrap();
        let list: Vec<ShortcutBackup> =
            value.as_array().unwrap().iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
        assert_eq!(list[0].target, r"C:\D\Discord.exe");
    }
}
