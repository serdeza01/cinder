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
mod gateway;
mod http_hooks;
mod install;
mod launcher;
mod plugins;
mod proxy;
mod state;
mod store;
mod tray;
mod ui;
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
use crate::config::{Config, Paths};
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
}

/// Lets `println!` and the logs reach the terminal when cinder is started from
/// one (it is a windowless app).
fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Logs to the console (when there is one) and to `cinder.log` (the previous
/// one is kept as `cinder.old.log`).
fn init_tracing(verbose: bool, log_file: Option<PathBuf>) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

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
        .init();
}

fn main() {
    attach_parent_console();
    let cli = Cli::parse();
    let runs_app = matches!(cli.command, None | Some(Cmd::Launch | Cmd::Background | Cmd::Run));
    let log_file = if runs_app { Paths::resolve().ok().map(|p| p.root.join("cinder.log")) } else { None };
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
    let paths = Paths::resolve()?;
    let cfg = Config::load_or_create(&paths.config)?;
    match cli.command {
        None => interactive(paths, cfg, cli.verbose),
        Some(Cmd::Launch | Cmd::Run) => run_app(paths, cfg, cli.verbose, Start::OpenDiscord),
        Some(Cmd::Background) => run_app(paths, cfg, cli.verbose, Start::Background),
        Some(Cmd::Install) => {
            let ca = Ca::load_or_create(&paths)?;
            let exe = install::install(&paths, &cfg, &ca)?;
            println!("cinder installed in {}", exe.display());
            Ok(())
        }
        Some(Cmd::Uninstall) => {
            let ca = Ca::load_or_create(&paths)?;
            install::uninstall(&paths, &cfg, &ca)?;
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

/// Double-click on cinder.exe: install on first run, update when a newer
/// copy is started, then open Discord through cinder.
fn interactive(paths: Paths, cfg: Config, verbose: bool) -> Result<()> {
    let installed = install::installed_exe()?;
    let current = std::env::current_exe()?;
    let is_installed_copy = current.canonicalize().ok() == installed.canonicalize().ok();

    if !install::is_installed(&paths) {
        let ok = ui::ask(
            "Install cinder?\n\n\
             cinder adds mods to Discord Phoenix: deleted and edited messages stay visible, \
             hidden typing indicator, device icons, mutual groups…\n\n\
             It will:\n\
             • install a local certificate that only works for Discord domains (Windows will ask you to confirm),\n\
             • start with Windows, in the tray near the clock,\n\
             • make your Discord shortcuts open Discord through cinder.\n\n\
             You can uninstall it at any time from its tray icon.",
        );
        if !ok {
            return Ok(());
        }
        let ca = Ca::load_or_create(&paths)?;
        let exe = install::install(&paths, &cfg, &ca)?;
        ui::info(
            "cinder is installed!\n\n\
             Discord will now open through cinder. Right-click the cinder icon near the clock \
             to turn mods on or off, or to learn how everything works.",
        );
        start_detached(&exe, "launch")?;
        return Ok(());
    }

    if !is_installed_copy {
        // A newer cinder.exe was started: replace the installed one.
        if let Some(token) = read_control_token(&paths) {
            proxy::send_control(cfg.proxy.port, &token, "exit");
            std::thread::sleep(Duration::from_millis(1500));
        }
        std::fs::copy(&current, &installed).with_context(|| format!("updating {}", installed.display()))?;
        info!("installed copy updated");
        start_detached(&installed, "launch")?;
        return Ok(());
    }

    run_app(paths, cfg, verbose, Start::OpenDiscord)
}

fn start_detached(exe: &std::path::Path, arg: &str) -> Result<()> {
    std::process::Command::new(exe).arg(arg).spawn().with_context(|| format!("starting {}", exe.display()))?;
    Ok(())
}

fn read_control_token(paths: &Paths) -> Option<String> {
    std::fs::read_to_string(paths.root.join("control.token")).ok().map(|t| t.trim().to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    OpenDiscord,
    Background,
}

/// Starts the proxy, the watchdog and the tray icon. If cinder is already
/// running, asks it to open Discord instead and exits.
fn run_app(paths: Paths, cfg: Config, verbose: bool, start: Start) -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    let port = cfg.proxy.port;
    let listener = match rt.block_on(TcpListener::bind(("127.0.0.1", port))) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if start == Start::OpenDiscord {
                if let Some(token) = read_control_token(&paths) {
                    if proxy::send_control(port, &token, "launch") {
                        info!("cinder is already running: asked it to open Discord");
                        return Ok(());
                    }
                }
            }
            if start == Start::Background {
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

    let app = App::new(cfg, paths.clone(), verbose, ca, store, attachments)?;
    std::fs::write(paths.root.join("control.token"), &app.control_token)?;
    info!("cinder {} listening on 127.0.0.1:{port}", env!("CARGO_PKG_VERSION"));
    print_features(&app);

    rt.spawn(proxy::serve(listener, app.clone()));
    rt.spawn(periodic_cleanup(app.clone()));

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
