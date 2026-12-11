//! Tray icon (near the clock on Windows, in the menu bar on macOS) with the
//! cinder menu: turn mods on or off,
//! clear the history, restart Discord, uninstall, quit.

use std::sync::Arc;

use anyhow::Result;
use tokio::runtime::Handle;
use tracing::{info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

use crate::config::{Config, Paths};
use crate::plugins::{commands, presence};
use crate::state::App;
use crate::{install, launcher, proxy, ui};

const HOW_IT_WORKS: &str = "\
cinder adds mods to Discord Phoenix.

• Deleted messages stay visible in red, their images are tinted red.
• Edited messages show their previous versions in grey above them.
• React 🗑️ to a deleted or edited message to forget it.
• Type !cinder clear in a chat to forget its history (!cinder clear all for every chat). These commands are never sent.
• Your typing indicator is hidden from others.
• ✍️ shows who is typing to you in your DM list.
• 💻 📱 🌐 🎮 after a name show which devices someone is using.
• Profiles list the group DMs you share with that person (click a group to open it).

Open Discord as usual: cinder starts it for you. Use this menu to turn each mod on or off.";

/// Icon: a small ember (orange to red disc).
fn ember_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    let c = (SIZE as f32 - 1.0) / 2.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - c;
            let dy = y as f32 - c - 1.5;
            let d = (dx * dx + dy * dy).sqrt() / 14.0;
            let alpha = ((1.0 - d) * 12.0).clamp(0.0, 1.0);
            let t = d.clamp(0.0, 1.0);
            let r = 255.0;
            let g = 210.0 * (1.0 - t) + 50.0 * t;
            let b = 90.0 * (1.0 - t) + 40.0 * t;
            rgba.extend_from_slice(&[r as u8, g as u8, b as u8, (alpha * 255.0) as u8]);
        }
    }
    Ok(Icon::from_rgba(rgba, SIZE, SIZE)?)
}

struct Items {
    logger: CheckMenuItem,
    attachments: CheckMenuItem,
    silent_typing: CheckMenuItem,
    typing_indicator: CheckMenuItem,
    devices: CheckMenuItem,
    mutual_groups: CheckMenuItem,
    clear: MenuItem,
    restart: MenuItem,
    folder: MenuItem,
    autostart: CheckMenuItem,
    auto_attach: CheckMenuItem,
    help: MenuItem,
    uninstall: MenuItem,
    quit: MenuItem,
}

fn build_menu(app: &App) -> Result<(Menu, Items)> {
    let cfg = app.cfg();
    let items = Items {
        logger: CheckMenuItem::new("Keep deleted && edited messages", true, cfg.message_logger.enabled, None),
        attachments: CheckMenuItem::new("Keep deleted images && files", true, cfg.attachments.cache, None),
        silent_typing: CheckMenuItem::new("Hide my typing indicator", true, cfg.silent_typing.enabled, None),
        typing_indicator: CheckMenuItem::new(
            "Show who is typing in my DM list",
            true,
            cfg.typing_indicator.dms || cfg.typing_indicator.groups,
            None,
        ),
        devices: CheckMenuItem::new("Show device icons (💻 📱 🌐)", true, cfg.platform_indicators.enabled, None),
        mutual_groups: CheckMenuItem::new("Show mutual groups in profiles", true, cfg.mutual_groups.enabled, None),
        clear: MenuItem::new("Forget all deleted && edited messages", true, None),
        restart: MenuItem::new("Restart Discord with cinder", true, None),
        folder: MenuItem::new("Open cinder's folder", true, None),
        autostart: CheckMenuItem::new(
            "Start with Windows",
            true,
            install::autostart_enabled(cfg.launcher.channel),
            None,
        ),
        auto_attach: CheckMenuItem::new("Always open Discord through cinder", true, cfg.general.auto_attach, None),
        help: MenuItem::new("How it works…", true, None),
        uninstall: MenuItem::new("Uninstall cinder…", true, None),
        quit: MenuItem::new("Quit cinder", true, None),
    };
    let menu = Menu::new();
    let title = MenuItem::new(
        format!("cinder {} — {} (Phoenix)", env!("CARGO_PKG_VERSION"), cfg.launcher.channel.label()),
        false,
        None,
    );
    menu.append(&title)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&items.logger)?;
    menu.append(&items.attachments)?;
    menu.append(&items.silent_typing)?;
    menu.append(&items.typing_indicator)?;
    menu.append(&items.devices)?;
    menu.append(&items.mutual_groups)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&items.clear)?;
    menu.append(&items.restart)?;
    menu.append(&items.folder)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&items.autostart)?;
    menu.append(&items.auto_attach)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&items.help)?;
    menu.append(&items.uninstall)?;
    menu.append(&items.quit)?;
    Ok((menu, items))
}

enum Next {
    Continue,
    Quit,
}

fn handle(app: &Arc<App>, rt: &Handle, items: &Items, event: &MenuEvent) -> Next {
    let id = &event.id;
    if id == items.logger.id() {
        let on = items.logger.is_checked();
        app.update_cfg(|c| c.message_logger.enabled = on);
        info!("message logger {}", if on { "on" } else { "off" });
    } else if id == items.attachments.id() {
        let on = items.attachments.is_checked();
        app.update_cfg(|c| c.attachments.cache = on);
        app.attachments.set_config(app.cfg().attachments.clone());
    } else if id == items.silent_typing.id() {
        let on = items.silent_typing.is_checked();
        app.update_cfg(|c| c.silent_typing.enabled = on);
    } else if id == items.typing_indicator.id() {
        let on = items.typing_indicator.is_checked();
        app.update_cfg(|c| {
            c.typing_indicator.dms = on;
            c.typing_indicator.groups = on;
        });
    } else if id == items.devices.id() {
        let on = items.devices.is_checked();
        app.update_cfg(|c| c.platform_indicators.enabled = on);
        presence::refresh_names(app);
    } else if id == items.mutual_groups.id() {
        let on = items.mutual_groups.is_checked();
        app.update_cfg(|c| c.mutual_groups.enabled = on);
    } else if id == items.clear.id() {
        if ui::ask("Forget every deleted and edited message kept by cinder?\n\nDeleted messages will disappear from Discord, edited ones will only show their current version.") {
            match commands::forget_all(app, None) {
                Ok(n) => ui::info(&format!("{n} message(s) forgotten.")),
                Err(e) => ui::error(&format!("Could not clear the history: {e:#}")),
            }
        }
    } else if id == items.restart.id() {
        let app = app.clone();
        rt.spawn_blocking(move || {
            if let Err(e) = launcher::ensure_running(&app, &[]) {
                warn!("restarting Discord: {e:#}");
            }
        });
    } else if id == items.folder.id() {
        let opener = if cfg!(windows) { "explorer" } else { "open" };
        let _ = std::process::Command::new(opener).arg(&app.paths.root).spawn();
    } else if id == items.autostart.id() {
        let on = items.autostart.is_checked();
        if let Err(e) = install::set_autostart(app.cfg().launcher.channel, on) {
            ui::error(&format!("Could not change the startup setting: {e:#}"));
        }
    } else if id == items.auto_attach.id() {
        let on = items.auto_attach.is_checked();
        app.update_cfg(|c| c.general.auto_attach = on);
    } else if id == items.help.id() {
        ui::info(HOW_IT_WORKS);
    } else if id == items.uninstall.id() {
        if ui::ask(
            "Uninstall cinder?\n\nDiscord shortcuts and startup will be restored, the local certificate removed, and Discord restarted without cinder.",
        ) {
            // The other Discord channels give their Discord back and exit too.
            let me = app.cfg().launcher.channel;
            for channel in install::installed_channels().into_iter().filter(|c| *c != me) {
                if let Ok(paths) = Paths::resolve(channel) {
                    let port = Config::load_or_create(&paths.config, channel).map(|c| c.proxy.port);
                    let token = std::fs::read_to_string(paths.root.join("control.token"));
                    if let (Ok(port), Ok(token)) = (port, token) {
                        proxy::send_control(port, token.trim(), "quit");
                    }
                }
            }
            if let Err(e) = launcher::restart_without_cinder(app) {
                warn!("restarting Discord: {e:#}");
            }
            if let Err(e) = install::uninstall_everything(&app.ca) {
                ui::error(&format!("Uninstall failed: {e:#}"));
                return Next::Continue;
            }
            if ui::ask("Also delete the messages and images kept by cinder?") {
                if let Some(base) = app.paths.ca_dir.parent() {
                    let _ = std::fs::remove_dir_all(base);
                }
                if let Some(parent) = app.paths.attachments.parent() {
                    let _ = std::fs::remove_dir_all(parent);
                }
            }
            ui::info("cinder was uninstalled.");
            return Next::Quit;
        }
    } else if id == items.quit.id() {
        if app.cfg().launcher.restart_discord_on_quit {
            if let Err(e) = launcher::restart_without_cinder(app) {
                warn!("restarting Discord: {e:#}");
            }
        }
        return Next::Quit;
    }
    Next::Continue
}

fn tray_icon(app: &App, menu: Menu) -> Result<tray_icon::TrayIcon> {
    Ok(TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!("cinder — mods for {} (Phoenix)", app.cfg().launcher.channel.label()))
        .with_icon(ember_icon()?)
        .build()?)
}

/// Shows the tray icon and runs the Windows message loop until "Quit".
#[cfg(windows)]
pub fn run(app: Arc<App>, rt: Handle) -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, TranslateMessage, MSG};

    let (menu, items) = build_menu(&app)?;
    let _tray = tray_icon(&app, menu)?;

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if r <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Next::Quit = handle(&app, &rt, &items, &event) {
                info!("cinder is quitting");
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Shows the menu bar icon and runs the macOS event loop until "Quit".
#[cfg(target_os = "macos")]
pub fn run(app: Arc<App>, rt: Handle) -> Result<()> {
    use tao::event::{Event, StartCause};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};

    let event_loop = EventLoopBuilder::<MenuEvent>::with_user_event().build();
    let proxy = std::sync::Mutex::new(event_loop.create_proxy());
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = proxy.lock().unwrap().send_event(event);
    }));
    let (menu, items) = build_menu(&app)?;
    let mut menu = Some(menu);
    let mut tray = None;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            // On macOS the icon must be created once the event loop runs.
            Event::NewEvents(StartCause::Init) => {
                if let Some(menu) = menu.take() {
                    match tray_icon(&app, menu) {
                        Ok(icon) => tray = Some(icon),
                        Err(e) => warn!("menu bar icon: {e:#}"),
                    }
                }
            }
            Event::UserEvent(event) => {
                if let Next::Quit = handle(&app, &rt, &items, &event) {
                    info!("cinder is quitting");
                    tray.take();
                    std::process::exit(0);
                }
            }
            _ => {}
        }
    })
}
