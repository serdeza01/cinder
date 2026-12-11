//! cinder : mod local pour Discord Phoenix.
//!
//! Phoenix (le client Discord natif en Rust) est lancé avec un proxy local. Le
//! proxy déchiffre uniquement le trafic des domaines Discord, grâce à une CA
//! locale limitée à ces domaines, et les plugins modifient les événements du
//! gateway et quelques réponses de l'API. Le binaire de Phoenix n'est jamais
//! modifié.

mod ca;
mod cdn_cache;
mod codec;
mod config;
mod gateway;
mod http_hooks;
mod launcher;
mod plugins;
mod proxy;
mod state;
mod store;
mod util;

use std::time::Duration;

use anyhow::{bail, Result};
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
#[command(name = "cinder", version, about = "Mod local pour Discord Phoenix")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
    /// Logs détaillés (routes HTTP et événements du gateway, jamais leur contenu)
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Démarre le proxy et lance Phoenix (commande par défaut)
    Run {
        /// Démarre seulement le proxy, sans lancer Phoenix
        #[arg(long)]
        no_launch: bool,
        /// Ferme Phoenix s'il est déjà ouvert, puis le relance via le proxy
        #[arg(long)]
        restart: bool,
    },
    /// Installe le certificat local (limité aux domaines Discord)
    InstallCa,
    /// Retire le certificat local
    UninstallCa,
    /// Affiche les chemins des fichiers de cinder
    Paths,
    /// Affiche la configuration actuelle
    Config,
}

/// Logs dans la console et dans `cinder.log` (l'ancien est gardé en `cinder.old.log`).
fn init_tracing(verbose: bool, log_file: Option<std::path::PathBuf>) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let default = if verbose { "cinder=debug,warn" } else { "cinder=info,warn" };
    let filter = EnvFilter::try_from_env("CINDER_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    let file = log_file.and_then(|path| {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
        std::fs::File::create(&path).ok()
    });
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_target(false)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(file_layer)
        .init();
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let is_run = matches!(cli.command, None | Some(Cmd::Run { .. }));
    let log_file = if is_run { Paths::resolve().ok().map(|p| p.root.join("cinder.log")) } else { None };
    init_tracing(cli.verbose, log_file);
    // ring : pas besoin de CMake/NASM pour compiler (aws-lc-rs en aurait besoin).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let interactive = cli.command.is_none();
    if let Err(e) = real_main(cli).await {
        eprintln!("\nErreur : {e:#}");
        if interactive {
            // Lancé par double-clic : on laisse la fenêtre ouverte pour lire l'erreur.
            eprintln!("\nAppuie sur Entrée pour fermer.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
        std::process::exit(1);
    }
}

async fn real_main(cli: Cli) -> Result<()> {
    let paths = Paths::resolve()?;
    let cfg = Config::load_or_create(&paths.config)?;
    match cli.command.unwrap_or(Cmd::Run { no_launch: false, restart: false }) {
        Cmd::InstallCa => ca::install(&paths, &Ca::load_or_create(&paths)?),
        Cmd::UninstallCa => ca::uninstall(&Ca::load_or_create(&paths)?),
        Cmd::Paths => {
            paths.print();
            Ok(())
        }
        Cmd::Config => {
            println!("# {}\n{}", paths.config.display(), cfg.to_toml()?);
            Ok(())
        }
        Cmd::Run { no_launch, restart } => run(paths, cfg, cli.verbose, no_launch, restart).await,
    }
}

async fn run(paths: Paths, cfg: Config, verbose: bool, no_launch: bool, restart: bool) -> Result<()> {
    let ca = Ca::load_or_create(&paths)?;
    if !ca::is_installed(&ca)? {
        println!("Premier lancement : installation du certificat local.");
        ca::install(&paths, &ca)?;
    }

    let store = Store::open(&paths.db)?;
    let pruned = store.prune(cfg.message_logger.retention_days, cfg.message_logger.log_retention_days)?;
    if pruned > 0 {
        info!("{pruned} ancien(s) message(s) nettoyé(s)");
    }
    let attachments = AttachmentCache::new(paths.attachments.clone(), cfg.attachments.clone());
    if let Err(e) = attachments.prune() {
        warn!("nettoyage du cache des pièces jointes : {e}");
    }

    let launcher_cfg = cfg.launcher.clone();
    let app = App::new(cfg, verbose, ca, store, attachments)?;
    let listener = TcpListener::bind(("127.0.0.1", app.cfg.proxy.port)).await.map_err(|e| {
        anyhow::anyhow!("port {} indisponible ({e}) : cinder tourne déjà ?", app.cfg.proxy.port)
    })?;
    let addr = listener.local_addr()?;
    info!("proxy prêt sur {addr}");
    print_features(&app);

    let server = tokio::spawn(proxy::serve(listener, app.clone()));

    if no_launch {
        info!("mode --no-launch : lance Phoenix avec HTTPS_PROXY=http://{addr}");
        tokio::signal::ctrl_c().await?;
        return Ok(());
    }

    let root = launcher::discord_root(&launcher_cfg)?;
    let launch_cfg = launcher_cfg.clone();
    tokio::task::spawn_blocking(move || launcher::launch(&launch_cfg, addr, restart)).await??;

    // Laisse Phoenix démarrer, puis surveille sa fermeture.
    tokio::time::sleep(Duration::from_secs(10)).await;
    let mut periodic = tokio::time::interval(Duration::from_secs(5));
    let mut last_prune = std::time::Instant::now();
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if launcher_cfg.close_discord_on_exit {
                    let root = root.clone();
                    let n = tokio::task::spawn_blocking(move || launcher::kill_phoenix(&root)).await?;
                    if n > 0 {
                        info!("Phoenix fermé (il ne peut pas fonctionner sans le proxy)");
                    }
                } else {
                    warn!("cinder s'arrête : relance Discord normalement pour qu'il se reconnecte");
                }
                break;
            }
            _ = periodic.tick() => {
                let root = root.clone();
                let running = tokio::task::spawn_blocking(move || !launcher::running_phoenix(&root).is_empty()).await?;
                if !running {
                    info!("Phoenix est fermé, arrêt de cinder");
                    break;
                }
                if last_prune.elapsed() > Duration::from_secs(3600) {
                    last_prune = std::time::Instant::now();
                    let app = app.clone();
                    tokio::task::spawn_blocking(move || {
                        let c = &app.cfg.message_logger;
                        let _ = app.store.prune(c.retention_days, c.log_retention_days);
                        let _ = app.attachments.prune();
                    });
                }
            }
        }
        if server.is_finished() {
            bail!("le proxy s'est arrêté");
        }
    }
    Ok(())
}

fn print_features(app: &App) {
    let on_off = |b: bool| if b { "activé" } else { "désactivé" };
    let c = &app.cfg;
    info!(
        "message logger : {} (modifs {}, suppressions {})",
        on_off(c.message_logger.enabled),
        on_off(c.message_logger.log_edits),
        on_off(c.message_logger.log_deletes)
    );
    info!("cache des pièces jointes : {}", on_off(c.attachments.cache));
    info!("typing silencieux : {}", on_off(c.silent_typing.enabled));
    info!("groupes en commun : {}", on_off(c.mutual_groups.enabled));
    info!("indicateur d'appareil : {}", on_off(c.platform_indicators.enabled));
    info!(
        "typing dans la liste : MP {}, groupes {}",
        on_off(c.typing_indicator.dms),
        on_off(c.typing_indicator.groups)
    );
}
