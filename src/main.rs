//! cinder: client mod for Discord Phoenix.
//!
//! Phoenix (Discord's native Rust client) is started with a local proxy. The
//! proxy only decrypts the traffic of Discord domains, thanks to a local
//! certificate authority limited to those domains, and the plugins change
//! gateway events and a few API responses. Phoenix's binary is never modified.

#![windows_subsystem = "windows"]

mod ca;
mod cdn_cache;
mod codec;
mod config;
mod discord_api;
mod gateway;
mod health;
mod http_hooks;
mod install;
mod journal;
mod launcher;
mod overlay;
mod plugins;
mod proxy;
mod safe_mode;
mod settings;
mod state;
mod store;
mod tray;
mod ui;
mod update;
mod util;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::ca::Ca;
use crate::cdn_cache::AttachmentCache;
use crate::config::{Config, Paths, ReleaseChannel};
use crate::state::App;
use crate::store::Store;

#[derive(Parser)]
#[command(name = "cinder", version, about = "Client mod for Discord Phoenix")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
    /// Detailed logs (HTTP routes and gateway events, never their content)
    #[arg(short, long, global = true)]
    verbose: bool,
    /// Which Discord to work with (each one has its own cinder instance)
    #[arg(long, global = true, value_enum, default_value_t = ReleaseChannel::Stable)]
    channel: ReleaseChannel,
    /// Wait until the proxy port is free (a cinder that is updating hands over)
    #[arg(long, global = true, hide = true)]
    wait_port: bool,
}

#[derive(Subcommand, Clone, Copy, PartialEq, Eq)]
enum Cmd {
    /// Start cinder and open Discord through it (used by the Discord shortcuts)
    Launch,
    /// Start cinder in the tray without opening Discord (used at Windows startup)
    Background,
    /// Same as `launch`, for development
    Run,
    /// Install cinder (certificate, startup, Discord shortcuts)
    Install,
    /// Uninstall cinder and restore everything
    Uninstall,
    /// Install the local certificate only
    InstallCa,
    /// Remove the local certificate only
    UninstallCa,
    /// Print where cinder keeps its files
    Paths,
    /// Restart in the background after an update, without touching Discord.
    /// Newer versions must keep this command: older ones start them with it.
    #[command(hide = true)]
    Resume,
}

/// Lets `println!` and the logs reach the terminal when cinder is started from
/// one (it is a windowless app).
fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Logs to the console (when there is one) and to `cinder.log` (the previous
/// one is kept as `cinder.old.log`).
fn init_tracing(verbose: bool, log_file: Option<PathBuf>) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    journal::init_time_zone();
    let default = if verbose { "cinder=debug,warn" } else { "cinder=info,warn" };
    let filter = EnvFilter::try_from_env("CINDER_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    let file = log_file.and_then(|path| {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
        std::fs::File::create(&path).ok()
    });
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer().with_target(false).with_ansi(false).with_writer(std::sync::Mutex::new(f))
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(file_layer)
        .with(journal::Layer)
        .init();
    journal::log_crashes();
}

fn main() {
    attach_parent_console();
    let cli = Cli::parse();
    let runs_app = matches!(cli.command, None | Some(Cmd::Launch | Cmd::Background | Cmd::Run | Cmd::Resume));
    let log_file = if runs_app { Paths::resolve(cli.channel).ok().map(|p| p.root.join("cinder.log")) } else { None };
    init_tracing(cli.verbose, log_file);
    // ring: no CMake/NASM needed to build (aws-lc-rs would need them).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    if let Err(e) = real_main(cli) {
        warn!("{e:#}");
        ui::error(&format!("cinder: {e:#}"));
        std::process::exit(1);
    }
    std::process::exit(0);
}

fn real_main(cli: Cli) -> Result<()> {
    let paths = Paths::resolve(cli.channel)?;
    let cfg = Config::load_or_create(&paths.config, cli.channel)?;
    match cli.command {
        None => interactive(paths, cfg, cli.verbose, cli.wait_port),
        Some(Cmd::Launch | Cmd::Run) => run_app(paths, cfg, cli.verbose, Start::OpenDiscord, cli.wait_port),
        Some(Cmd::Background) => run_app(paths, cfg, cli.verbose, Start::Background, cli.wait_port),
        Some(Cmd::Resume) => run_app(paths, cfg, cli.verbose, Start::Resume, true),
        Some(Cmd::Install) => {
            let ca = Ca::load_or_create(&paths)?;
            let exe = install::install(&paths, &cfg, &ca)?;
            println!("cinder installed for {} in {}", cli.channel.label(), exe.display());
            Ok(())
        }
        Some(Cmd::Uninstall) => {
            let ca = Ca::load_or_create(&paths)?;
            install::uninstall_everything(&ca)?;
            println!("cinder uninstalled");
            Ok(())
        }
        Some(Cmd::InstallCa) => ca::install(&paths, &Ca::load_or_create(&paths)?),
        Some(Cmd::UninstallCa) => ca::uninstall(&Ca::load_or_create(&paths)?),
        Some(Cmd::Paths) => {
            paths.print();
            Ok(())
        }
    }
}

fn labels(channels: &[ReleaseChannel]) -> String {
    channels.iter().map(|c| c.label()).collect::<Vec<_>>().join(", ")
}

const INSTALL_INTRO: &str = "cinder adds mods to Discord Phoenix: deleted and edited messages stay visible, \
     hidden typing indicator, device icons, mutual groups…\n\n\
     It will:\n\
     • install a local certificate that only works for Discord domains (your system will ask you to confirm),\n\
     • start when you log in, as an icon near the clock (menu bar on macOS),\n\
     • open Discord through cinder.\n\n\
     You can uninstall it at any time from its tray icon, and add or remove a Discord version on its settings page.";

/// Why some installed Discord versions are not offered.
fn old_app_note(old: &[ReleaseChannel]) -> String {
    let verb = if old.len() == 1 { "uses" } else { "use" };
    format!(
        "{} {verb} the old Discord app, not Phoenix: cinder cannot work with it. To use cinder with it, \
         switch it to Phoenix (App Settings → Phoenix), then run cinder again.",
        labels(old)
    )
}

/// The question asked for each Discord version, in order: the first one
/// explains the install, the next ones are short.
fn install_questions(available: &[ReleaseChannel], old: &[ReleaseChannel]) -> Vec<String> {
    let mut intro = INSTALL_INTRO.to_string();
    if available.len() > 1 {
        intro.push_str(&format!("\n\nDiscord Phoenix was found for {}: cinder asks for each one.", labels(available)));
    }
    if !old.is_empty() {
        intro.push_str(&format!("\n\n{}", old_app_note(old)));
    }
    available
        .iter()
        .enumerate()
        .map(|(i, c)| match i {
            0 => format!("{intro}\n\nInstall cinder for {}?", c.label()),
            _ => format!("Install cinder for {} too?", c.label()),
        })
        .collect()
}

/// Asks which Discord versions to install cinder for, one at a time.
fn choose_channels(available: &[ReleaseChannel], old: &[ReleaseChannel]) -> Vec<ReleaseChannel> {
    let questions = install_questions(available, old);
    available.iter().zip(questions).filter(|(_, q)| ui::ask(q)).map(|(c, _)| *c).collect()
}

/// Discord versions that switched to Phoenix since the install, never offered
/// yet: asked once each, installed if wanted. Returns the new ones.
fn offer_new_channels(installed: &[ReleaseChannel], available: &[ReleaseChannel]) -> Result<Vec<ReleaseChannel>> {
    let offered = install::offered_channels();
    let new: Vec<ReleaseChannel> =
        available.iter().copied().filter(|c| !installed.contains(c) && !offered.contains(c)).collect();
    if new.is_empty() {
        return Ok(Vec::new());
    }
    let chosen: Vec<ReleaseChannel> = new
        .iter()
        .copied()
        .filter(|c| {
            ui::ask(&format!(
                "{} uses Discord Phoenix. Use cinder with it too?\n\nYou can change this later on cinder's settings page.",
                c.label()
            ))
        })
        .collect();
    install::remember_offered(&new);
    if !chosen.is_empty() {
        install::install_channels(&chosen)?;
    }
    Ok(chosen)
}

/// Starts the installed cinder: Discord opens for `primary`, the other
/// channels get their tray instance (their watchdog attaches their Discord).
fn start_installed(exe: &std::path::Path, channels: &[ReleaseChannel], primary: ReleaseChannel) -> Result<()> {
    for channel in channels {
        let args =
            if *channel == primary { install::launch_args(*channel) } else { install::background_args(*channel) };
        std::process::Command::new(exe).args(&args).spawn().with_context(|| format!("starting {}", exe.display()))?;
    }
    Ok(())
}

/// Double-click on cinder.exe: install on first run, update when a newer
/// copy is started, then open Discord through cinder.
fn interactive(paths: Paths, cfg: Config, verbose: bool, wait_port: bool) -> Result<()> {
    let installed = install::installed_exe()?;
    let current = std::env::current_exe()?;
    let is_installed_copy = current.canonicalize().ok() == installed.canonicalize().ok();
    let installed_channels = install::installed_channels();
    let available = launcher::phoenix_channels();

    if installed_channels.is_empty() {
        let old = launcher::old_app_channels();
        if available.is_empty() && !old.is_empty() {
            anyhow::bail!("{}", old_app_note(&old));
        }
        if available.is_empty() {
            anyhow::bail!(
                "Discord Phoenix was not found on this PC.\n\nInstall Discord, switch it to Phoenix \
                 (App Settings → Phoenix), then run cinder again."
            );
        }
        let chosen = choose_channels(&available, &old);
        install::remember_offered(&available);
        if chosen.is_empty() {
            return Ok(());
        }
        let exe = install::install_channels(&chosen)?;
        ui::info(
            "cinder is installed!\n\n\
             Discord will now open through cinder. Click the cinder icon near the clock (menu bar on macOS) \
             to turn mods on or off, or to learn how everything works.",
        );
        start_installed(&exe, &chosen, chosen[0])?;
        return Ok(());
    }

    if !is_installed_copy {
        // A newer cinder.exe was started: replace the installed one.
        for channel in &installed_channels {
            let channel_paths = Paths::resolve(*channel)?;
            let channel_cfg = Config::load_or_create(&channel_paths.config, *channel)?;
            if let Some(token) = install::read_control_token(&channel_paths) {
                proxy::send_control(channel_cfg.proxy.port, &token, "exit");
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
        std::fs::copy(&current, &installed).with_context(|| format!("updating {}", installed.display()))?;
        install::record_version(&installed_channels, env!("CARGO_PKG_VERSION"));
        info!("installed copy updated");
        let mut channels = installed_channels.clone();
        channels.extend(offer_new_channels(&installed_channels, &available)?);
        start_installed(&installed, &channels, installed_channels[0])?;
        return Ok(());
    }

    // Discord PTB or Canary switched to Phoenix after the install.
    for channel in offer_new_channels(&installed_channels, &available)? {
        std::process::Command::new(&installed).args(install::background_args(channel)).spawn()?;
    }

    run_app(paths, cfg, verbose, Start::OpenDiscord, wait_port)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    OpenDiscord,
    Background,
    /// After an update: Discord is left as it is.
    Resume,
}

/// Starts the proxy, the watchdog and the tray icon. If cinder is already
/// running, asks it to open Discord instead and exits. With `wait_port`, waits
/// for the cinder being replaced by an update to free the port first.
fn run_app(paths: Paths, cfg: Config, verbose: bool, start: Start, wait_port: bool) -> Result<()> {
    // A version downloaded earlier is installed now, before Discord uses cinder.
    if !wait_port && update::install_at_start(&cfg) {
        return Ok(());
    }
    let rt = tokio::runtime::Runtime::new()?;
    let port = cfg.proxy.port;
    let waiting_since = std::time::Instant::now();
    let bind = || rt.block_on(TcpListener::bind(("127.0.0.1", port)));
    let mut bound = bind();
    while wait_port
        && waiting_since.elapsed() < Duration::from_secs(30)
        && matches!(&bound, Err(e) if e.kind() == std::io::ErrorKind::AddrInUse)
    {
        std::thread::sleep(Duration::from_millis(250));
        bound = bind();
    }
    let listener = match bound {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if start == Start::OpenDiscord {
                if let Some(token) = install::read_control_token(&paths) {
                    if proxy::send_control(port, &token, "launch") {
                        info!("cinder is already running: asked it to open Discord");
                        return Ok(());
                    }
                }
            }
            if matches!(start, Start::Background | Start::Resume) {
                return Ok(());
            }
            anyhow::bail!("port {port} is already in use by another program");
        }
        Err(e) => return Err(e.into()),
    };

    let ca = Ca::load_or_create(&paths)?;
    if !ca::is_installed(&ca)? {
        ca::install(&paths, &ca)?;
    }
    let store = Store::open(&paths.db)?;
    let pruned = store.prune(cfg.message_logger.retention_days, cfg.message_logger.log_retention_days)?;
    if pruned > 0 {
        info!("{pruned} old message(s) cleaned up");
    }
    let attachments = AttachmentCache::new(paths.attachments.clone(), cfg.attachments.clone());
    if let Err(e) = attachments.prune() {
        warn!("cleaning the attachment cache: {e}");
    }

    // After an update, the settings page that is open keeps working.
    let token = if wait_port { install::read_control_token(&paths) } else { None };
    let app = App::new(cfg, paths.clone(), verbose, ca, store, attachments, token)?;
    std::fs::write(paths.root.join("control.token"), &app.control_token)?;
    info!("cinder {} listening on 127.0.0.1:{port}", env!("CARGO_PKG_VERSION"));
    print_features(&app);

    rt.spawn(proxy::serve(listener, app.clone()));
    rt.spawn(periodic_cleanup(app.clone()));
    rt.spawn(update::run(app.clone()));
    rt.spawn(plugins::status::run(app.clone()));
    rt.spawn(plugins::guilds::run(app.clone()));
    rt.spawn(plugins::reminders::run(app.clone()));
    overlay::start(app.clone());

    {
        let cfg = app.cfg();
        let paths = paths.clone();
        rt.spawn_blocking(move || install::repair_shortcuts(&paths, &cfg));
    }

    match start {
        Start::OpenDiscord => {
            let app = app.clone();
            rt.spawn_blocking(move || {
                if let Err(e) = launcher::ensure_running(&app, &[]) {
                    warn!("starting Discord Phoenix: {e:#}");
                    ui::error(&format!("cinder could not start Discord Phoenix:\n{e:#}"));
                }
            });
        }
        Start::Resume => {}
        Start::Background => {
            // Discord used to start with Windows: cinder starts it instead.
            let discord_autostart = install::load_state(&paths).and_then(|s| s.discord_autostart).is_some();
            if discord_autostart {
                let app = app.clone();
                rt.spawn_blocking(move || {
                    if let Err(e) = launcher::ensure_running(&app, &["--start-inactive"]) {
                        warn!("starting Discord Phoenix: {e:#}");
                    }
                });
            }
        }
    }
    launcher::spawn_watchdog(app.clone());

    tray::run(app, rt.handle().clone())?;
    rt.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}

async fn periodic_cleanup(app: Arc<App>) {
    let mut every_hour = tokio::time::interval(Duration::from_secs(3600));
    every_hour.tick().await;
    loop {
        every_hour.tick().await;
        let app = app.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let c = app.cfg();
            let _ = app.store.prune(c.message_logger.retention_days, c.message_logger.log_retention_days);
            let _ = app.attachments.prune();
        })
        .await;
    }
}

fn print_features(app: &App) {
    let on_off = |b: bool| if b { "on" } else { "off" };
    let c = app.cfg();
    info!(
        "message logger: {} (edits {}, deletions {})",
        on_off(c.message_logger.enabled),
        on_off(c.message_logger.log_edits),
        on_off(c.message_logger.log_deletes)
    );
    info!("attachment cache: {}", on_off(c.attachments.cache));
    info!("silent typing: {}", on_off(c.silent_typing.enabled));
    info!("typing indicator: DMs {}, group DMs {}", on_off(c.typing_indicator.dms), on_off(c.typing_indicator.groups));
    info!("device indicators: {}", on_off(c.platform_indicators.enabled));
    info!("mutual groups: {}", on_off(c.mutual_groups.enabled));
}

#[cfg(test)]
mod install_dialog_tests {
    use super::*;

    #[test]
    fn asks_for_each_discord_version() {
        let all = [ReleaseChannel::Stable, ReleaseChannel::Ptb];
        let q = install_questions(&all, &[ReleaseChannel::Canary]);
        assert_eq!(q.len(), 2);
        assert!(q[0].starts_with("cinder adds mods"));
        assert!(q[0].contains("found for Discord, Discord PTB"));
        assert!(q[0].contains("Discord Canary uses the old Discord app"));
        assert!(q[0].ends_with("Install cinder for Discord?"));
        assert_eq!(q[1], "Install cinder for Discord PTB too?");
        let one = install_questions(&[ReleaseChannel::Ptb], &[]);
        assert!(!one[0].contains("asks for each one"));
        assert!(one[0].ends_with("Install cinder for Discord PTB?"));
        assert!(old_app_note(&[ReleaseChannel::Stable, ReleaseChannel::Ptb])
            .starts_with("Discord, Discord PTB use the old"));
    }
}
