//! Tray icon (near the clock on Windows, in the menu bar on macOS) with the
//! cinder menu: turn mods on or off,
//! clear the history, restart Discord, uninstall, quit.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::Result;
use tokio::runtime::Handle;
use tracing::{info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::config::{Config, Paths};
use crate::plugins::commands;
use crate::settings::{self, web, Category, Mod};
use crate::state::App;
use crate::{install, launcher, proxy, ui, update};

const HOW_IT_WORKS: &str = "\
cinder adds mods to Discord Phoenix.

• Deleted messages stay visible in red, their images are tinted red.
• Edited messages show their previous versions in grey above them.
• Reply 🗑️ to a deleted or edited message (or react 🗑️) to forget it.
• Type !cinder clear in a chat to forget its history (!cinder clear all for every chat). These commands are never sent.
• Your typing indicator is hidden from others.
• ✍️ shows who is typing to you in your DM list.
• 💻 📱 🌐 🎮 after a name show which devices someone is using.
• Profiles list the group DMs you share with that person (click a group to open it).
• cinder tells you when a new version is out, and on Windows installs it by itself.

Open Discord as usual: cinder starts it for you. Turn each mod on or off from this menu, from Settings… (every option), or in Discord with !cinder mods.";

/// Icon: a small ember (orange to red disc).
fn ember_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    Ok(Icon::from_rgba(ember_rgba(SIZE), SIZE, SIZE)?)
}

/// The ember, `size` pixels wide, as RGBA (tray icon, app icon in Discord).
pub fn ember_rgba(size: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let scale = size as f32 / 32.0;
    let c = (size as f32 - 1.0) / 2.0;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c - 1.5 * scale;
            let d = (dx * dx + dy * dy).sqrt() / (14.0 * scale);
            let alpha = ((1.0 - d) * 12.0).clamp(0.0, 1.0);
            let t = d.clamp(0.0, 1.0);
            let r = 255.0;
            let g = 210.0 * (1.0 - t) + 50.0 * t;
            let b = 90.0 * (1.0 - t) + 40.0 * t;
            rgba.extend_from_slice(&[r as u8, g as u8, b as u8, (alpha * 255.0) as u8]);
        }
    }
    rgba
}

struct Items {
    /// Check for updates, or install the new version.
    update: MenuItem,
    /// Pause every mod (safe mode), or turn them back on.
    pause: MenuItem,
    /// One check item per mod.
    mods: Vec<(Mod, CheckMenuItem)>,
    settings: MenuItem,
    clear: MenuItem,
    restart: MenuItem,
    folder: MenuItem,
    autostart: CheckMenuItem,
    auto_attach: CheckMenuItem,
    help: MenuItem,
    uninstall: MenuItem,
    quit: MenuItem,
}

/// Menus read `&` as a shortcut marker: `&&` shows a `&`.
fn menu_text(text: &str) -> String {
    text.replace('&', "&&")
}

fn build_menu(app: &App) -> Result<(Menu, Items)> {
    let cfg = app.cfg();
    let startup = if cfg!(windows) { "Start with Windows" } else { "Start at login" };
    let (update_text, update_enabled) = update::menu_label(&app.updates.status());
    let items = Items {
        update: MenuItem::new(update_text, update_enabled, None),
        pause: MenuItem::new(pause_label(app), true, None),
        mods: Mod::all().map(|m| (m, CheckMenuItem::new(menu_text(m.label()), true, m.is_on(&cfg), None))).collect(),
        settings: MenuItem::new("Settings…", true, None),
        clear: MenuItem::new("Forget all deleted && edited messages", true, None),
        restart: MenuItem::new("Restart Discord with cinder", true, None),
        folder: MenuItem::new("Open cinder's folder", true, None),
        autostart: CheckMenuItem::new(startup, true, install::autostart_enabled(cfg.launcher.channel), None),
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
    menu.append(&items.update)?;
    menu.append(&items.pause)?;
    menu.append(&PredefinedMenuItem::separator())?;
    // One submenu per category: there are too many mods for one menu.
    for category in Category::ALL {
        let entries: Vec<&CheckMenuItem> =
            items.mods.iter().filter(|(m, _)| m.info().category == category).map(|(_, item)| item).collect();
        if entries.is_empty() {
            continue;
        }
        let submenu = Submenu::new(menu_text(&format!("{} {}", category.emoji(), category.label())), true);
        for item in entries {
            submenu.append(item)?;
        }
        menu.append(&submenu)?;
    }
    menu.append(&items.settings)?;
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

/// Puts the check marks back in line with the settings, after a change made
/// from the settings page or with `!cinder on|off`.
fn sync(app: &App, items: &Items) {
    let cfg = app.cfg();
    for (m, item) in &items.mods {
        item.set_checked(m.is_on(&cfg));
    }
    items.auto_attach.set_checked(cfg.general.auto_attach);
    items.autostart.set_checked(install::autostart_enabled(cfg.launcher.channel));
}

fn pause_label(app: &App) -> &'static str {
    if app.safe.is_active() {
        "▶ Turn the mods back on (paused)"
    } else {
        "Pause all mods"
    }
}

fn tooltip(app: &App) -> String {
    let mut text = format!("cinder — mods for {} (Phoenix)", app.cfg().launcher.channel.label());
    if app.safe.is_active() {
        text.push_str("\nMods paused (safe mode)");
    }
    let status = app.updates.status();
    if let (true, Some(latest)) = (status.available, &status.latest) {
        text.push_str(&format!("\nUpdate available: cinder {latest}"));
    }
    text
}

/// The update item and the tooltip follow the update status.
fn sync_update(app: &App, items: &Items, tray: Option<&TrayIcon>) {
    let (text, enabled) = update::menu_label(&app.updates.status());
    items.update.set_text(text);
    items.update.set_enabled(enabled);
    if let Some(tray) = tray {
        let _ = tray.set_tooltip(Some(tooltip(app)));
    }
}

/// Every second: follows changes made elsewhere (settings, updates) and
/// shows the notifications waiting.
struct Follower {
    seen: u64,
    seen_update: u64,
    seen_safe: u64,
}

impl Follower {
    fn new(app: &App) -> Self {
        Self {
            seen: app.cfg_version.load(Ordering::Relaxed),
            seen_update: app.updates.changes.load(Ordering::Relaxed),
            seen_safe: app.safe.changes.load(Ordering::Relaxed),
        }
    }

    fn follow(&mut self, app: &App, items: &Items, tray: Option<&TrayIcon>) {
        let now = app.cfg_version.load(Ordering::Relaxed);
        if now != self.seen {
            self.seen = now;
            sync(app, items);
        }
        let now = app.updates.changes.load(Ordering::Relaxed);
        if now != self.seen_update {
            self.seen_update = now;
            sync_update(app, items, tray);
        }
        let now = app.safe.changes.load(Ordering::Relaxed);
        if now != self.seen_safe {
            self.seen_safe = now;
            items.pause.set_text(pause_label(app));
            if let Some(tray) = tray {
                let _ = tray.set_tooltip(Some(tooltip(app)));
            }
        }
        for (title, text) in app.take_notices() {
            show_notification(tray, &title, &text);
        }
    }
}

/// A notification from the tray icon (a toast on Windows 10 and 11).
#[cfg(windows)]
fn show_notification(tray: Option<&TrayIcon>, title: &str, text: &str) {
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_INFO, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW,
    };

    fn copy(dst: &mut [u16], text: &str) {
        let wide: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
        dst[..wide.len()].copy_from_slice(&wide);
        dst[wide.len()] = 0;
    }

    let Some(tray) = tray else { return };
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray.window_handle();
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
    copy(&mut nid.szInfoTitle, title);
    copy(&mut nid.szInfo, text);
    // tray-icon does not say which id it gave the icon, but the icon has its
    // own window: the id that this window accepts is the right one.
    for id in 0..16 {
        nid.uID = id;
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) } != 0 {
            return;
        }
    }
    warn!("cannot show the notification \"{title}\"");
}

#[cfg(target_os = "macos")]
fn show_notification(_tray: Option<&TrayIcon>, title: &str, text: &str) {
    ui::notify(title, text);
}

enum Next {
    Continue,
    Quit,
}

fn handle(app: &Arc<App>, rt: &Handle, items: &Items, event: &MenuEvent) -> Next {
    let id = &event.id;
    if let Some((m, item)) = items.mods.iter().find(|(_, item)| item.id() == id) {
        let on = item.is_checked();
        settings::set_mod(app, *m, on);
        info!("{} {}", m.id(), if on { "on" } else { "off" });
    } else if id == items.update.id() {
        update::start_from_menu(app, rt);
    } else if id == items.pause.id() {
        if app.safe.is_active() {
            app.safe.leave();
            app.notify(
                "cinder's mods are back on",
                "Restart Discord from the cinder menu so that every mod works again.",
            );
        } else {
            app.safe.enter(app, "You paused the mods.", true);
        }
    } else if id == items.settings.id() {
        web::open_page(app);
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
        settings::update(app, |c| c.general.auto_attach = on);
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

fn tray_icon(app: &App, menu: Menu) -> Result<TrayIcon> {
    Ok(TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip(tooltip(app)).with_icon(ember_icon()?).build()?)
}

/// Shows the tray icon and runs the Windows message loop until "Quit".
#[cfg(windows)]
pub fn run(app: Arc<App>, rt: Handle) -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, SetTimer, TranslateMessage, MSG};

    let (menu, items) = build_menu(&app)?;
    let tray = tray_icon(&app, menu)?;
    let mut follower = Follower::new(&app);
    // Wakes the loop every second to follow changes made elsewhere.
    unsafe { SetTimer(std::ptr::null_mut(), 0, 1000, None) };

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
        follower.follow(&app, &items, Some(&tray));
        if app.quit.load(Ordering::Relaxed) {
            info!("cinder is quitting");
            return Ok(());
        }
    }
    Ok(())
}

/// Shows the menu bar icon and runs the macOS event loop until "Quit".
#[cfg(target_os = "macos")]
pub fn run(app: Arc<App>, rt: Handle) -> Result<()> {
    use std::time::{Duration, Instant};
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
    let mut follower = Follower::new(&app);
    event_loop.run(move |event, _, control_flow| {
        // Wakes up every second to follow changes made elsewhere.
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(1));
        follower.follow(&app, &items, tray.as_ref());
        if app.quit.load(Ordering::Relaxed) {
            info!("cinder is quitting");
            tray.take();
            std::process::exit(0);
        }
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
