//! Starting Discord Phoenix through cinder, and watching it.
//!
//! Phoenix is started with `--proxy-server=http://127.0.0.1:<port>`: only that
//! process goes through cinder, the rest of the system is not affected. If
//! Phoenix is started some other way (old shortcut, `discord://` link, update),
//! the watchdog restarts it through cinder.

use std::collections::HashMap;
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

/// What a release channel's Discord is on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordApp {
    /// Discord Phoenix: cinder works with it.
    Phoenix,
    /// Installed, but it starts the old app (Electron), which cinder cannot change.
    OldApp,
    /// Not installed.
    Missing,
}

/// The app Discord's launcher is set to start (`distribution` in
/// `launcher_settings.toml`), if the file says.
#[cfg_attr(not(windows), allow(dead_code))]
fn launcher_distribution(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("launcher_settings.toml")).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    table.get("distribution")?.as_str().map(str::to_string)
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

    /// Which app a channel's Discord starts. Discord's launcher reads
    /// `launcher_settings.toml` (`distribution = "phoenix"`): set to the old
    /// app, a `phoenix-<version>` folder left from before must not count.
    pub fn app_of(cfg: &LauncherConfig) -> DiscordApp {
        let Ok(root) = discord_root(cfg) else { return DiscordApp::Missing };
        let old_app_set = launcher_distribution(&root).is_some_and(|d| !d.to_ascii_lowercase().contains("phoenix"));
        if !old_app_set && locate(cfg).is_ok() {
            DiscordApp::Phoenix
        } else if discord_launcher(cfg).is_some() {
            DiscordApp::OldApp
        } else {
            DiscordApp::Missing
        }
    }

    /// Discord's own launcher, which starts whatever app Discord is set to
    /// (`<root>\Discord.exe`, or `Update.exe --processStart Discord.exe`).
    pub fn discord_launcher(cfg: &LauncherConfig) -> Option<Command> {
        let root = discord_root(cfg).ok()?;
        let exe = exe_name(cfg.channel);
        let mut cmd = if root.join(exe).is_file() {
            Command::new(root.join(exe))
        } else if root.join("Update.exe").is_file() {
            let mut cmd = Command::new(root.join("Update.exe"));
            cmd.args(["--processStart", exe]);
            cmd
        } else {
            return None;
        };
        cmd.current_dir(&root);
        Some(cmd)
    }

    /// Phoenix executables live in `<root>\phoenix-<version>\`.
    pub fn owns(install: &PhoenixInstall, exe: &Path) -> bool {
        exe.starts_with(&install.root)
            && exe.parent().and_then(|p| p.file_name()).is_some_and(|n| n.to_string_lossy().starts_with("phoenix-"))
    }

    /// Ids of the processes whose executable is named `name` (case-insensitive).
    /// A Toolhelp snapshot only lists names: it is much cheaper than reading
    /// every process's path and command line.
    pub fn pids_named(name: &std::ffi::OsStr) -> Vec<u32> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };

        let lower = |c: u16| if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) { c + 32 } else { c };
        let wanted: Vec<u16> = name.encode_wide().map(lower).collect();
        let mut pids = Vec::new();
        // SAFETY: the snapshot handle is checked and closed, and the entry is a
        // plain struct whose size is set as the API requires.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return pids;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snapshot, &mut entry);
            while ok != 0 {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                let exe = &entry.szExeFile[..len];
                if exe.len() == wanted.len() && exe.iter().zip(&wanted).all(|(a, b)| lower(*a) == *b) {
                    pids.push(entry.th32ProcessID);
                }
                ok = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        pids
    }

    /// Ids of the processes that own a window and whose executable is named
    /// `name`. Listing windows costs a fraction of listing processes. `cache`
    /// remembers, for each window owner, whether its executable has that name.
    pub fn window_owners_named(name: &std::ffi::OsStr, cache: &mut HashMap<u32, bool>) -> Vec<u32> {
        use std::collections::HashSet;
        use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId};

        unsafe extern "system" fn collect(hwnd: HWND, owners: LPARAM) -> BOOL {
            let owners = &mut *(owners as *mut HashSet<u32>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            owners.insert(pid);
            1
        }

        let mut owners: HashSet<u32> = HashSet::new();
        // SAFETY: the callback only runs during the call, while `owners` lives.
        unsafe {
            EnumWindows(Some(collect), &mut owners as *mut HashSet<u32> as LPARAM);
        }
        cache.retain(|pid, _| owners.contains(pid));
        owners.into_iter().filter(|pid| *cache.entry(*pid).or_insert_with(|| image_named(*pid, name))).collect()
    }

    /// Is the executable of process `pid` named `name`?
    fn image_named(pid: u32, name: &std::ffi::OsStr) -> bool {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: the handle is checked and closed, the buffer outlives the call.
        let ok = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
            CloseHandle(process);
            ok != 0
        };
        let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize]));
        ok && path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name))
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

    /// Phoenix, or nothing: the old app is not told apart on macOS.
    pub fn app_of(cfg: &LauncherConfig) -> DiscordApp {
        if locate(cfg).is_ok() {
            DiscordApp::Phoenix
        } else {
            DiscordApp::Missing
        }
    }

    pub fn discord_launcher(_cfg: &LauncherConfig) -> Option<Command> {
        None
    }

    /// Phoenix executables live inside its app bundle.
    pub fn owns(install: &PhoenixInstall, exe: &Path) -> bool {
        exe.starts_with(&install.root)
    }

    /// Ids of the processes named `name`, without reading their paths and
    /// command lines.
    pub fn pids_named(name: &std::ffi::OsStr) -> Vec<u32> {
        let Ok(mut sys) = System::new() else { return Vec::new() };
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        sys.processes().iter().filter(|(_, p)| p.name() == name).map(|(pid, _)| pid.as_u32()).collect()
    }

    /// Windows cannot be listed cheaply without extra permissions on macOS:
    /// the watchdog relies on its regular full scans.
    pub fn window_owners_named(_name: &std::ffi::OsStr, _cache: &mut HashMap<u32, bool>) -> Vec<u32> {
        Vec::new()
    }
}

#[cfg(windows)]
pub use platform::discord_root;
pub use platform::{app_of, locate};

/// Discord Phoenix's version (from its newest `phoenix-<version>` folder),
/// for the health page and bug reports.
pub fn discord_version(cfg: &LauncherConfig) -> Option<String> {
    #[cfg(windows)]
    let dir = {
        let exe = platform::exe_name(cfg.channel);
        latest_versioned_dir(&discord_root(cfg).ok()?, |d| d.join(exe).exists())?
    };
    #[cfg(not(windows))]
    let dir = locate(cfg)
        .ok()?
        .exe
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("phoenix-")))?
        .to_path_buf();
    dir.file_name()?.to_str()?.strip_prefix("phoenix-").map(str::to_string)
}

/// What a release channel's Discord is on this computer.
pub fn channel_app(channel: ReleaseChannel) -> DiscordApp {
    app_of(&LauncherConfig { channel, ..Default::default() })
}

/// Release channels with Discord Phoenix installed on this computer.
pub fn phoenix_channels() -> Vec<ReleaseChannel> {
    ReleaseChannel::ALL.into_iter().filter(|c| channel_app(*c) == DiscordApp::Phoenix).collect()
}

/// Release channels whose Discord starts the old app.
pub fn old_app_channels() -> Vec<ReleaseChannel> {
    ReleaseChannel::ALL.into_iter().filter(|c| channel_app(*c) == DiscordApp::OldApp).collect()
}

/// Is this Discord Phoenix running (with or without cinder)? `true` when the
/// processes cannot be listed, so that nothing is done while unsure.
pub fn is_running(cfg: &LauncherConfig) -> bool {
    let Ok(install) = locate(cfg) else { return false };
    Processes::new().map(|mut procs| !procs.phoenix(&install).is_empty()).unwrap_or(true)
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
    fn new() -> Result<Self> {
        let kind = ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet).with_cmd(UpdateKind::OnlyIfNotSet);
        let sys = System::new_with_specifics(RefreshKind::nothing().with_processes(kind))
            .map_err(|e| anyhow::anyhow!("cannot list processes: {e}"))?;
        Ok(Self { sys, kind })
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

    /// For each of `pids` whose executable is known: was it started as
    /// Phoenix's main process without cinder?
    fn verdicts(&mut self, install: &PhoenixInstall, pids: &[u32], flag: &str) -> Vec<(u32, bool)> {
        let pids: Vec<sysinfo::Pid> = pids.iter().map(|p| sysinfo::Pid::from_u32(*p)).collect();
        self.sys.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, self.kind);
        pids.iter()
            .filter_map(|pid| {
                let p = self.sys.process(*pid)?;
                let exe = p.exe()?;
                let detached = install.is_main(exe) && !format!("{:?}", p.cmd()).contains(flag);
                Some((pid.as_u32(), detached))
            })
            .collect()
    }
}

/// What the watchdog checks every second.
///
/// Listing the processes takes several milliseconds on a busy computer (the
/// system returns every thread too), which is too much to do every second.
/// So every second the watchdog only looks at the owners of windows, which is
/// almost free, and lists every process from time to time in case Phoenix
/// runs without a window. A process is inspected once, when it appears.
struct Watch {
    procs: Processes,
    /// Inspected processes: started as Phoenix without cinder?
    verdicts: HashMap<u32, bool>,
    flag: String,
    last_full_scan: Option<Instant>,
    /// Owners of windows: is their executable named like Phoenix's?
    window_owners: HashMap<u32, bool>,
}

/// How often the watchdog lists every process.
const FULL_SCAN_EVERY: Duration = Duration::from_secs(if cfg!(windows) { 10 } else { 2 });

impl Watch {
    fn new() -> Result<Self> {
        Ok(Self {
            procs: Processes::new()?,
            verdicts: HashMap::new(),
            flag: String::new(),
            last_full_scan: None,
            window_owners: HashMap::new(),
        })
    }

    /// Forgets what was seen, after Phoenix was restarted.
    fn reset(&mut self) {
        self.verdicts.clear();
        self.last_full_scan = None;
    }

    /// Is Phoenix running without cinder?
    fn detached(&mut self, install: &PhoenixInstall, flag: &str) -> bool {
        if self.flag != flag {
            self.reset();
            self.flag = flag.to_string();
        }
        let Some(name) = install.exe.file_name() else { return false };
        let pids = if self.last_full_scan.is_none_or(|t| t.elapsed() >= FULL_SCAN_EVERY) {
            self.last_full_scan = Some(Instant::now());
            let pids = platform::pids_named(name);
            self.verdicts.retain(|pid, _| pids.contains(pid));
            pids
        } else {
            platform::window_owners_named(name, &mut self.window_owners)
        };
        let new: Vec<u32> = pids.into_iter().filter(|pid| !self.verdicts.contains_key(pid)).collect();
        if !new.is_empty() {
            let verdicts = self.procs.verdicts(install, &new, flag);
            self.verdicts.extend(verdicts);
        }
        self.verdicts.values().any(|detached| *detached)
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

/// Opens a `discord://` link in Discord. A second Phoenix hands the link to the
/// one that runs and exits at once (its own rule); when none runs, it starts
/// with it, through cinder.
pub fn open_link(cfg: &LauncherConfig, port: u16, link: &str) -> Result<()> {
    let exe = locate(cfg)?.exe;
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap_or(Path::new(".")));
    cmd.arg(proxy_flag(port)).args(["--url", "--", link]);
    spawn_detached(cmd).with_context(|| format!("cannot start {}", exe.display()))
}

/// Makes sure Phoenix runs through cinder: restarts it if it runs without.
pub fn ensure_running(app: &App, extra_args: &[&str]) -> Result<()> {
    let cfg = app.cfg();
    if app_of(&cfg.launcher) == DiscordApp::OldApp {
        return open_old_app(app, &cfg.launcher);
    }
    let install = locate(&cfg.launcher)?;
    let mut procs = Processes::new()?;
    let flag = proxy_flag(cfg.proxy.port);
    if procs.phoenix(&install).iter().any(|p| p.main && !p.cmd.contains(&flag)) {
        let n = procs.kill(&install);
        info!("Discord Phoenix was running without cinder: closed ({n} process(es))");
        wait_until_closed(&mut procs, &install);
    }
    launch(&cfg.launcher, cfg.proxy.port, extra_args)
}

/// This channel's Discord now starts the old app, which cinder cannot change:
/// Discord is opened as it would be without cinder, so that it keeps working.
fn open_old_app(app: &App, cfg: &LauncherConfig) -> Result<()> {
    let cmd = platform::discord_launcher(cfg).context("Discord's launcher was not found")?;
    spawn_detached(cmd)?;
    warn!("{} starts the old Discord app, not Phoenix: opened without cinder", cfg.channel.label());
    app.notify(
        &format!("{} opened without cinder", cfg.channel.label()),
        "It uses the old Discord app, not Phoenix: cinder only works with Phoenix.",
    );
    Ok(())
}

/// Closes Phoenix and restarts it without cinder (when cinder quits), so that
/// Discord keeps working.
pub fn restart_without_cinder(app: &App) -> Result<()> {
    let cfg = app.cfg();
    let install = locate(&cfg.launcher)?;
    let mut procs = Processes::new()?;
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
            let mut watch = match Watch::new() {
                Ok(watch) => watch,
                Err(e) => {
                    warn!("watchdog disabled: {e:#}");
                    return;
                }
            };
            let mut last_restart: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let cfg = app.cfg();
                if !cfg.general.auto_attach {
                    continue;
                }
                if last_restart.is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
                    continue;
                }
                let Ok(install) = locate(&cfg.launcher) else { continue };
                if watch.detached(&install, &proxy_flag(cfg.proxy.port)) {
                    if app_of(&cfg.launcher) != DiscordApp::Phoenix {
                        // A Phoenix left from before, while Discord is set to the old app.
                        watch.reset();
                        continue;
                    }
                    info!("Discord Phoenix was started without cinder: restarting it through cinder");
                    last_restart = Some(Instant::now());
                    if let Err(e) = ensure_running(&app, &[]) {
                        warn!("restarting Discord Phoenix: {e:#}");
                    }
                    watch.reset();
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

    #[cfg(windows)]
    #[test]
    fn tells_phoenix_from_the_old_app() {
        let root = std::env::temp_dir().join(format!("cinder-test-discord-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = LauncherConfig {
            channel: ReleaseChannel::Ptb,
            discord_dir: root.display().to_string(),
            ..Default::default()
        };
        assert_eq!(app_of(&cfg), DiscordApp::Missing);
        std::fs::create_dir_all(root.join("app-1.0.1")).unwrap();
        std::fs::write(root.join("Update.exe"), "").unwrap();
        assert_eq!(app_of(&cfg), DiscordApp::OldApp, "old app only");
        std::fs::create_dir_all(root.join("phoenix-2.0.5")).unwrap();
        std::fs::write(root.join(r"phoenix-2.0.5\DiscordPTB.exe"), "").unwrap();
        assert_eq!(app_of(&cfg), DiscordApp::Phoenix, "no launcher setting: the folder counts");
        std::fs::write(root.join("launcher_settings.toml"), "distribution = \"electron\"\n").unwrap();
        assert_eq!(app_of(&cfg), DiscordApp::OldApp, "set to the old app: the Phoenix folder left does not count");
        std::fs::write(root.join("launcher_settings.toml"), "distribution = \"phoenix\"\n").unwrap();
        assert_eq!(app_of(&cfg), DiscordApp::Phoenix);
        std::fs::write(root.join("launcher_settings.toml"), "not toml [").unwrap();
        assert_eq!(app_of(&cfg), DiscordApp::Phoenix, "unreadable setting: the folder counts");
        let _ = std::fs::remove_dir_all(&root);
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

/// `cargo test --release -- --ignored --nocapture watchdog_cost` measures what
/// the watchdog costs each second.
#[cfg(test)]
mod bench {
    use super::*;

    fn per_call(mut f: impl FnMut()) -> Duration {
        f();
        let start = Instant::now();
        for _ in 0..50 {
            f();
        }
        start.elapsed() / 50
    }

    #[test]
    #[ignore = "benchmark"]
    fn watchdog_cost() {
        let install = locate(&LauncherConfig::default()).unwrap_or(PhoenixInstall {
            root: PathBuf::from("/nowhere"),
            exe: PathBuf::from(if cfg!(windows) { "/nowhere/Discord.exe" } else { "/nowhere/Discord" }),
        });
        let flag = proxy_flag(47815);
        let mut procs = Processes::new().unwrap();
        let full = per_call(|| {
            procs.phoenix(&install);
        });
        let mut watch = Watch::new().unwrap();
        let cached = per_call(|| {
            watch.detached(&install, &flag);
        });
        eprintln!(
            "BENCH full scan {full:?}, watchdog check {cached:?}, detached: {}, verdicts: {:?}",
            watch.detached(&install, &flag),
            watch.verdicts
        );
    }
}
